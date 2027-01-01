//! [`BotCrew`]: the host's bots in a multiplayer lobby. Each bot is a [`BotPlayer`] driving its own [`ClientSession`]
//! over a loopback link that ends at the same [`HostAuthority`] as the network
//! peers, so it plays under exactly the same rules as a person (snapshots,
//! lanes, splits, dimension-hole copies, ghost bumpers).
//!
//! The crew owns the clients; the host runner calls [`BotCrew::update`] once a
//! frame (after `host.update(now)`). The host recognises the links by
//! [`crate::transport::LinkPath::Bot`] and seats them as bots: no persona, no
//! presence key, always ready, never recorded in a played-with book.
//!
//! The crew must be made on the hub whose host end the authority's transport
//! reads (directly, or through [`crate::MuxHostTransport`]).

use serde::{Deserialize, Serialize};use twang_core::Difficulty;

use crate::bot::BotPlayer;
use crate::client::{ClientPhase, ClientSession};
use crate::host::{HostAuthority, HostPhase, MAX_PLAYERS};
use crate::style::Style;
use crate::transport::{LoopbackConfig, LoopbackHub};

#[derive(Serialize, Deserialize)]struct CrewBot {
    peer: crate::transport::PeerKey,session: ClientSession,
    player: BotPlayer,
    name: String,
fray: Option<BotJournals>,}

#[derive(Serialize, Deserialize)]
struct BotJournals {
    player: u64,
    #[serde(deserialize_with = "decented_net::migration::bounded_vec::<_,_,268314>")]
    intents: Vec<u8>,
    #[serde(deserialize_with = "decented_net::migration::bounded_vec::<_,_,20498>")]
    delivery: Vec<u8>,
    lossy: u64,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct BotBinding {
    session: [u8; 16],
    descriptor: [u8; 32],
    host: [u8; 32],
    standby: [u8; 32],
}
impl From<&decented_net::migration::Context> for BotBinding {
    fn from(c: &decented_net::migration::Context) -> Self {
        Self {
            session: c.session,
            descriptor: c.descriptor,
            host: c.host,
            standby: c.standby,
        }
    }
}
#[derive(Serialize)]
struct CrewView<'a> {
    difficulty: Difficulty,
    seed: u64,
    added: u64,
    bots: Vec<&'a CrewBot>,
    armed: bool,
    migration_context: &'a Option<BotBinding>,
}

#[derive(Serialize, Deserialize)]pub struct BotCrew {
    #[serde(skip, default = "crate::migration::null_hub")]hub: LoopbackHub,
    difficulty: Difficulty,
    seed: u64,
    added: u64,
    #[serde(deserialize_with = "decented_net::migration::bounded_vec::<_,_,8>")]bots: Vec<CrewBot>,
armed: bool,
    migration_context: Option<BotBinding>,}

/// One bot's physics checkpoint: the player, then two encoded blobs.
#[cfg(test)]
type PhysicsCheckpoint = (u64, Vec<u8>, Vec<u8>);

impl BotCrew {
    pub(crate) fn migration_bindings(
        &self,
    ) -> impl Iterator<Item = (crate::transport::PeerKey, Option<twang_core::Slot>)> + '_ {
        self.bots.iter().map(|b| (b.peer, b.session.my_slot()))
    }
    /// Capture bot fields/controllers and all pending logical loopback messages
    /// at the same runner boundary as the host authority checkpoint.
    pub fn migration_checkpoint(&self) -> decented_net::migration::Result<Vec<u8>> {
        crate::migration::encode_component(&(
            crate::proto::PROTO_VERSION,
            self,
            if self.armed {
                None
            } else {
                Some(self.hub.migration_checkpoint()?)
            },
        ))
    }
    /// Reattach retained bot sessions to existing logical peers without Hello,
    /// Joined or Start. The caller uses the returned hub for its restored host.
    pub fn migration_restore(
        bytes: &[u8],
        clock: crate::transport::LoopClock,
    ) -> decented_net::migration::Result<(Self, LoopbackHub)> {
        if bytes.first() != Some(&crate::proto::PROTO_VERSION) {
            return Err(decented_net::migration::Error::Invalid("bot field protocol"));
        }
        let (_, mut crew, hub): (u8, Self, Option<Vec<u8>>) = crate::migration::decode_component(bytes)?;
        if crew.bots.len() > MAX_PLAYERS {
            return Err(decented_net::migration::Error::Bounds);
        }
        if crew.armed != hub.is_none() {
            return Err(decented_net::migration::Error::Conflict);
        }
        if crew.armed != crew.migration_context.is_some() {
            return Err(decented_net::migration::Error::Conflict);
        }
        if let Some(c) = &crew.migration_context {
            decented_net::migration::Context {
                session: c.session,
                descriptor: c.descriptor,
                host: c.host,
                standby: c.standby,
            }
            .validate()?;
        }
        let hub = match hub {
            Some(bytes) => LoopbackHub::migration_restore(&bytes, clock)?,
            None => LoopbackHub::new(clock, 0),
        };
        let mut peers = std::collections::BTreeSet::new();
        let mut players = std::collections::BTreeSet::new();
        for bot in &mut crew.bots {
            bot.session.migration_validate()?;
            bot.player.migration_validate()?;
            if !peers.insert(bot.peer) {
                return Err(decented_net::migration::Error::Conflict);
            }
            match (&bot.fray, crew.armed) {
                (Some(state), true) => {
                    if !players.insert(state.player) {
                        return Err(decented_net::migration::Error::Conflict);
                    }
                    decented_net::migration::IntentJournal::restore(&state.intents)?;
                    decented_net::migration::DeliveryJournal::restore(&state.delivery)?;
                }
                (None, false) => bot
                    .session
                    .migration_replace_transport(Box::new(hub.migration_attach(bot.peer)?)),
                _ => return Err(decented_net::migration::Error::Conflict),
            }
        }
        crew.hub = hub.clone();
        Ok((crew, hub))
    }pub fn new(hub: LoopbackHub, difficulty: Difficulty, seed: u64) -> BotCrew {
        BotCrew {
            hub,
            difficulty,
            seed,
            added: 0,
            bots: Vec::new(),
            armed: false,
            migration_context: None,
        }
    }

    /// Bots in the crew (the newest last).
    pub fn len(&self) -> usize {
        self.bots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bots.is_empty()
    }

    /// The one difficulty every bot plays at.
    pub fn difficulty(&self) -> Difficulty {
        self.difficulty
    }

    /// The names the crew's bots asked for, oldest first.
    pub fn names(&self) -> Vec<&str> {
        self.bots.iter().map(|b| b.name.as_str()).collect()
    }

    /// Add a bot called `name`, and make `difficulty` everyone's. Lobby only;
    /// people plus bots are at most [`MAX_PLAYERS`]. The seat appears in the
    /// host's lobby once the host has read the bot's hello (a frame or two).
    pub fn add_bot(&mut self, host: &HostAuthority, difficulty: Difficulty, name: &str) -> Result<(), String> {
        if self.armed {
            return Err("armed bot membership needs a committed session update".into());
        }self.prune();
        if host.phase() != HostPhase::Lobby {
            return Err("bots join in the lobby".into());
        }
        if host.human_count() + self.bots.len() >= MAX_PLAYERS {
            return Err("the lobby is full".into());
        }
        self.set_difficulty(difficulty);
        self.added += 1;
        let seed = self.seed.wrapping_add(97 * self.added);
        let style = Style::palette((self.added * 2 + 1) as u8 % 8);
        let link = self.hub.connect_bot(LoopbackConfig::PERFECT);
        let peer = link.migration_peer();
        let session = ClientSession::new(Box::new(link), name, style);
        self.bots.push(CrewBot {
            peer,session,
            player: BotPlayer::new(difficulty, seed),
            name: name.to_string(),
            fray: None,
        });
        Ok(())
    }

    /// Remove the most recently added bot (lobby only). `Ok(false)`: none to remove.
    pub fn remove_bot(&mut self, host: &HostAuthority) -> Result<bool, String> {
        if self.armed {
            return Err("armed bot membership needs a committed session update".into());
        }self.prune();
        if host.phase() != HostPhase::Lobby {
            return Err("bots leave from the lobby".into());
        }
        // Dropping the client closes its link: the host frees the seat.
        Ok(self.bots.pop().is_some())
    }

    /// The most other-field snapshots any one bot holds. The host does not relay
    /// snapshots to bots (they never read them), so this stays 0.
    pub fn snapshots_held(&self) -> usize {
        self.bots.iter().map(|b| b.session.snapshots().len()).max().unwrap_or(0)
    }

    /// Change every bot's difficulty (and the next one's). `false`: the crew
    /// is armed for host migration (its bots are in the armed image, so this
    /// lobby control is refused while arming holds the lobby, and after).
    pub fn set_difficulty(&mut self, difficulty: Difficulty) -> bool {
        if self.armed {
            return false;
        }
        self.difficulty = difficulty;
        for b in &mut self.bots {
            b.player.set_difficulty(difficulty);
        }
        true
    }

    /// One frame for every bot: drive, then update its session. Call after
    /// `host.update(now)` with the same clock. Bots whose seat the host took
    /// back (a person joined a full lobby) or whose host left are dropped.
    ///
    /// A no-op while the crew is armed for host migration (from arming's
    /// phase 2, and for as long as the room stays armed): armed bots run only
    /// through certified migration steps, as the authority's `update` does
    /// nothing while its lobby is frozen. The app may keep calling this every
    /// frame.
    pub fn update(&mut self, now: u64) {
        if self.armed {
            return;
        }
        for b in &mut self.bots {
            b.player.drive(&mut b.session, now);
            b.session.update(now);
        }
        self.prune();
    }

    pub(crate) fn migration_is_armed(&self) -> bool {
        self.armed
    }
    /// Both directions of the crew's loopback hub (the bots and the host's own
    /// player) are drained: [`BotCrew::migration_arm`] can run now.
    pub(crate) fn migration_loopback_quiet(&self) -> bool {
        self.hub.migration_quiescent().unwrap_or(false)
    }
    /// Undo [`BotCrew::migration_arm`] after an arming attempt failed before
    /// the room was armed: the bots return to ordinary loopback play with the
    /// fields they had (nothing ran while armed: the lobby was frozen).
    pub(crate) fn migration_disarm(&mut self) {
        for bot in &mut self.bots {
            bot.session.migration_unbind_bot_context();
            bot.fray = None;
        }
        self.migration_context = None;
        self.armed = false;
    }
    pub(crate) fn migration_validate_clock(
        &self,
        logical_ms: u64,
    ) -> decented_net::migration::Result<()> {
        if self.armed
            && self
                .bots
                .iter()
                .any(|b| b.session.migration_last_now() != Some(logical_ms))
        {
            return Err(decented_net::migration::Error::Invalid(
                "bot runner clock boundary",
            ));
        }
        Ok(())
    }
    pub fn migration_validate_members(
        &self,
        context: &decented_net::migration::Context,
        members: &[decented_net::migration::SessionMember],
        mux: bool,
    ) -> decented_net::migration::Result<()> {
        use decented_net::migration::Error;
        if !self.armed || self.migration_context.as_ref() != Some(&context.into()) {
            return Err(Error::Unauthorized);
        }
        if members.iter().filter(|m| m.key.is_none()).count() != self.bots.len() {
            return Err(Error::Conflict);
        }
        for bot in &self.bots {
            let state = bot.fray.as_ref().ok_or(Error::Gap)?;
            if !bot.session.migration_matches_bot_context(context) {
                return Err(Error::Unauthorized);
            }
            let peer = crate::transport::migration_local_peer(bot.peer, mux)?;
            if !members.iter().any(|m| {
                m.player == state.player
                    && m.logical_peer == peer
                    && m.key.is_none()
                    && bot.session.my_slot() == Some(m.seat)
            }) {
                return Err(Error::Conflict);
            }
        }
        Ok(())
    }
    /// Arm only at the frozen lobby barrier, after both directions of legacy
    /// loopback work have drained. Commit0 never certifies an old raw packet.
    pub fn migration_arm(
        &mut self,
        context: &decented_net::migration::Context,
        members: &[decented_net::migration::SessionMember],
        mux: bool,
    ) -> decented_net::migration::Result<()> {
        use decented_net::migration::{DeliveryJournal, Error, IntentJournal};
        if self.armed {
            return Err(Error::Closed);
        }
        context.validate()?;
        for bot in &self.bots {
            bot.session.migration_check_bot_context(context)?;
        }
        if !self.hub.migration_quiescent()? {
            return Err(Error::Gap);
        }
        let mut states = Vec::new();
        let mut players = std::collections::BTreeSet::new();
        for bot in &self.bots {
            if !matches!(bot.session.phase(), ClientPhase::Lobby) {
                return Err(Error::Invalid("bots arm only in the lobby"));
            }
            let peer = crate::transport::migration_local_peer(bot.peer, mux)?;
            let member = members
                .iter()
                .find(|m| m.logical_peer == peer && m.key.is_none())
                .ok_or(Error::Unauthorized)?;
            if bot.session.my_slot() != Some(member.seat) || !players.insert(member.player) {
                return Err(Error::Conflict);
            }
            states.push(BotJournals {
                player: member.player,
                intents: IntentJournal::default().checkpoint()?,
                delivery: DeliveryJournal::default().checkpoint()?,
                lossy: 0,
            });
        }
        if members.iter().filter(|m| m.key.is_none()).count() != states.len() {
            return Err(Error::Conflict);
        }
        for (bot, state) in self.bots.iter_mut().zip(states) {
            bot.session.migration_bind_bot_context(context)?;
            bot.fray = Some(state);
        }
        self.migration_context = Some(context.into());
        self.armed = true;
        Ok(())
    }
    /// Used on a fresh private runner. New intents and bot fields enter the
    /// complete candidate image together; the caller exposes pending intents
    /// to the authority only after that image commits. Recovery never drives
    /// the controller or advances the retained field clock.
    pub fn migration_step(
        &mut self,
        context: &decented_net::migration::Context,
        player: u64,
        now: u64,
        security_ms: u64,
        records: &[decented_net::migration::CertifiedOutput],
        recovering: bool,
    ) -> decented_net::migration::Result<crate::client::MigrationClientBatch> {
        self.migration_step_inner(context, player, now, security_ms, records, recovering)
    }
    pub fn migration_recovery_step(
        &mut self,
        context: &decented_net::migration::Context,
        player: u64,
        logical_ms: u64,
        security_ms: u64,
        records: &[decented_net::migration::CertifiedOutput],
    ) -> decented_net::migration::Result<crate::client::MigrationClientBatch> {
        self.migration_step_inner(context, player, logical_ms, security_ms, records, true)
    }
    fn migration_step_inner(
        &mut self,
        context: &decented_net::migration::Context,
        player: u64,
        now: u64,
        security_ms: u64,
        records: &[decented_net::migration::CertifiedOutput],
        recovering: bool,
    ) -> decented_net::migration::Result<crate::client::MigrationClientBatch> {
        use decented_net::migration::{Delivery, DeliveryJournal, Error, IntentJournal, MAX_BATCH};
        if !self.armed {
            return Err(Error::Closed);
        }
        if self.migration_context.as_ref() != Some(&context.into()) {
            return Err(Error::Unauthorized);
        }
        if records.len()
            > if recovering {
                decented_net::migration::MAX_OUTBOX_RECORDS
            } else {
                MAX_BATCH
            }
        {
            return Err(Error::Bounds);
        }
        let index = self
            .bots
            .iter()
            .position(|b| b.fray.as_ref().is_some_and(|s| s.player == player))
            .ok_or(Error::Unauthorized)?;
        let bytes = crate::migration::encode_component(&self.bots[index])?;
        let mut staged: CrewBot = crate::migration::decode_component(&bytes)?;
        let state = staged.fray.as_mut().ok_or(Error::Closed)?;
        let mut delivery = DeliveryJournal::restore(&state.delivery)?;
        let mut intents = IntentJournal::restore(&state.intents)?;
        let mut incoming = Vec::new();
        for record in records {
            record.verify(context)?;
            if record.output.recipient != player {
                return Err(Error::Unauthorized);
            }
            match record.output.delivery {
                Delivery::Reliable => {
                    delivery.apply_certified(context, player, record, |bytes| {
                        incoming.push(crate::transport::ClientNetEvent::Reliable(bytes.to_vec()));
                        Ok(())
                    })?;
                }
                Delivery::Lossy => {
                    if !recovering && record.output.sequence > state.lossy {
                        incoming.push(crate::transport::ClientNetEvent::Lossy(
                            record.output.bytes.clone(),
                        ));
                        state.lossy = record.output.sequence;
                    }
                }
            }
        }
        if recovering && staged.session.migration_last_now() != Some(now) {
            return Err(Error::Invalid("bot recovery must hold field time"));
        }
        let controller = &mut staged.player;
        let batch = if recovering {
            let mut batch = crate::client::MigrationClientBatch {
                reliable: vec![],
                lossy: vec![],
                events: vec![],
                closed: false,
            };
            // A retained outbox can span more than one original batch. Every
            // chunk stays private in this CrewBot until the whole restore and
            // crew budget pass; no controller or physics step runs between them.
            let chunks = incoming.chunks(MAX_BATCH).collect::<Vec<_>>();
            for chunk in if chunks.is_empty() {
                vec![&[][..]]
            } else {
                chunks
            } {
                let next = staged.session.migration_bot_step_at(
                    &mut intents,
                    now,
                    security_ms,
                    chunk,
                    true,
                    |_| Ok(()),
                )?;
                batch.reliable.extend(next.reliable);
                batch.lossy.extend(next.lossy);
                batch.events.extend(next.events);
                batch.closed |= next.closed;
            }
            batch
        } else {
            staged.session.migration_bot_step_at(
                &mut intents,
                now,
                security_ms,
                &incoming,
                false,
                |session| {
                    controller.drive(session, now);
                    Ok(())
                },
            )?
        };
        state.intents = intents.checkpoint()?;
        state.delivery = delivery.checkpoint()?;
        staged.session.migration_validate()?;
        staged.player.migration_validate()?;
        crate::migration::encode_component(&staged)?;
        let proposed = CrewView {
            difficulty: self.difficulty,
            seed: self.seed,
            added: self.added,
            bots: self
                .bots
                .iter()
                .enumerate()
                .map(|(i, bot)| if i == index { &staged } else { bot })
                .collect(),
            armed: self.armed,
            migration_context: &self.migration_context,
        };
        crate::migration::encode_component(&(proposed, None::<Vec<u8>>))?;
        self.bots[index] = staged;
        Ok(batch)
    }
    pub(crate) fn migration_revalidate_security(
        &mut self,
        root: &decented_net::migration::Root,
        promotion: &decented_net::migration::Promotion,
        security_ms: u64,
    ) -> decented_net::migration::Result<()> {
        use decented_net::migration::Error;
        if !self.armed || self.migration_context.as_ref() != Some(&(&root.context()?).into()) {
            return Err(Error::Unauthorized);
        }
        // This crew is a private fresh restore. No controller, field frame,
        // transport or intent append runs during the reset.
        for bot in &mut self.bots {
            bot.session
                .migration_revalidate_bot_security(root, promotion, security_ms)?;
        }
        Ok(())
    }
    #[cfg(test)]
    pub(crate) fn migration_security_clocks(&self) -> Vec<u64> {
        self.bots
            .iter()
            .map(|bot| bot.session.migration_security_now())
            .collect()
    }
    #[cfg(test)]
    pub(crate) fn migration_physics_checkpoints(
        &self,
    ) -> decented_net::migration::Result<Vec<PhysicsCheckpoint>> {
        self.bots
            .iter()
            .map(|bot| {
                Ok((
                    bot.fray
                        .as_ref()
                        .ok_or(decented_net::migration::Error::Closed)?
                        .player,
                    crate::migration::encode_component(&bot.session.sim().map(|sim| {
                        let mut sim = sim.clone();
                        sim.set_lanes(vec![]);
                        sim
                    }))?,
                    crate::migration::encode_component(&bot.player)?,
                ))
            })
            .collect()
    }
    pub fn migration_pending(
        &self,
        player: u64,
    ) -> decented_net::migration::Result<Vec<(u64, Vec<u8>)>> {
        let state = self
            .bots
            .iter()
            .filter_map(|b| b.fray.as_ref())
            .find(|s| s.player == player)
            .ok_or(decented_net::migration::Error::Unauthorized)?;
        Ok(
            decented_net::migration::IntentJournal::restore(&state.intents)?
                .pending()
                .map(|(n, b)| (n, b.to_vec()))
                .collect(),
        )
    }
    pub fn migration_cuts(&self) -> decented_net::migration::Result<Vec<(u64, u64, u64)>> {
        self.bots
            .iter()
            .map(|bot| {
                let state = bot
                    .fray
                    .as_ref()
                    .ok_or(decented_net::migration::Error::Closed)?;
                Ok((
                    state.player,
                    decented_net::migration::DeliveryJournal::restore(&state.delivery)?.applied(),
                    decented_net::migration::IntentJournal::restore(&state.intents)?.tail(),
                ))
            })
            .collect()
    }
    pub fn migration_journals(
        &self,
        player: u64,
    ) -> decented_net::migration::Result<(
        decented_net::migration::DeliveryJournal,
        decented_net::migration::IntentJournal,
    )> {
        let state = self
            .bots
            .iter()
            .filter_map(|b| b.fray.as_ref())
            .find(|s| s.player == player)
            .ok_or(decented_net::migration::Error::Unauthorized)?;
        Ok((
            decented_net::migration::DeliveryJournal::restore(&state.delivery)?,
            decented_net::migration::IntentJournal::restore(&state.intents)?,
        ))
    }
    pub(crate) fn migration_validate_inputs(
        &self,
        marks: &[decented_net::migration::Watermark],
        histories: &std::collections::BTreeMap<u64, decented_net::migration::HandledInputs>,
    ) -> decented_net::migration::Result<()> {
        use decented_net::migration::{Error, MAX_JOURNAL_RECORDS};
        for (player, applied, tail) in self.migration_cuts()? {
            let mark = marks
                .iter()
                .find(|m| m.player == player && !m.retired)
                .ok_or(Error::Gap)?;
            let history = histories.get(&player).ok_or(Error::Gap)?;
            let (_, intents) = self.migration_journals(player)?;
            if applied != mark.output_ack
                || history.handled() != mark.input
                || intents.acknowledged() > mark.input
                || tail
                    .checked_sub(mark.input)
                    .is_none_or(|n| n > MAX_JOURNAL_RECORDS as u64)
            {
                return Err(Error::Conflict);
            }
            for (sequence, bytes) in intents.pending() {
                if sequence <= history.handled() {
                    history.check(sequence, bytes)?;
                }
            }
        }
        Ok(())
    }
    /// Only a signed committed input watermark permits pruning original bytes.
    pub fn migration_acknowledge(
        &mut self,
        context: &decented_net::migration::Context,
        receipt: &decented_net::migration::Receipt,
    ) -> decented_net::migration::Result<()> {
        if self.migration_context.as_ref() != Some(&context.into()) {
            return Err(decented_net::migration::Error::Unauthorized);
        }
        receipt.verify(context)?;
        let mut replacement = Vec::new();
        for (index, bot) in self.bots.iter().enumerate() {
            let state = bot
                .fray
                .as_ref()
                .ok_or(decented_net::migration::Error::Closed)?;
            let mark = receipt
                .watermarks
                .iter()
                .find(|m| m.player == state.player && !m.retired)
                .ok_or(decented_net::migration::Error::Gap)?;
            let mut intents = decented_net::migration::IntentJournal::restore(&state.intents)?;
            intents.acknowledge(mark.input)?;
            replacement.push((index, intents.checkpoint()?));
        }
        for (index, bytes) in replacement {
            self.bots[index].fray.as_mut().unwrap().intents = bytes;
        }
        Ok(())}

    /// Drop the bots that are no longer linked to the host.
    fn prune(&mut self) {
        self.bots.retain(|b| {
            !matches!(
                b.session.phase(),
                ClientPhase::HostLeft | ClientPhase::Disconnected(_) | ClientPhase::Failed(_) | ClientPhase::Rejected(_)
            )
        });
    }
}
#[cfg(test)]
mod migration_tests {
    use super::*;
    use crate::proto::{self, StartInfo, ToClient, ToHost};
    use crate::{ClientSession, HostConfig, LoopClock};
    use decented_net::migration::*;
    fn armed_crew(
        count: usize,
    ) -> (
        BotCrew,
        HostAuthority,
        Context,
        decented_net::Keys,
        Vec<u64>,
    ) {
        let (clock, _) = LoopClock::manual();
        let hub = LoopbackHub::new(clock, 42);
        let mut host = HostAuthority::new(
            Box::new(hub.host()),
            HostConfig {
                seed: Some(42),
                ..HostConfig::default()
            },
        );
        let mut me =
            ClientSession::new(Box::new(hub.connect(LoopbackConfig::PERFECT)), "Player", 0);
        let mut crew = BotCrew::new(hub.clone(), Difficulty::Normal, 43);
        for i in 0..count {
            crew.add_bot(&host, Difficulty::Normal, &format!("Bot {i}"))
                .unwrap();
        }
        let original = decented_net::Keys::generate();
        let key = decented_net::Keys::generate();
        let context = Context {
            session: [1; 16],
            descriptor: [2; 32],
            host: original.public_key().to_bytes(),
            standby: key.public_key().to_bytes(),
        };
        assert_eq!(crew.migration_arm(&context, &[], false), Err(Error::Gap));
        for _ in 0..20 {
            me.update(0);
            host.update(0);
            crew.update(0);
            if hub.migration_quiescent().unwrap() {
                break;
            }
        }
        assert!(hub.migration_quiescent().unwrap());
        assert_eq!(host.phase(), HostPhase::Lobby);
        let members: Vec<_> = crew
            .bots
            .iter()
            .map(|bot| {
                let slot = bot.session.my_slot().unwrap();
                SessionMember {
                    player: u64::from(slot) + 1,
                    seat: slot,
                    key: None,
                    logical_peer: bot.peer,
                }
            })
            .collect();
        crew.migration_arm(&context, &members, false).unwrap();
        crew.migration_validate_members(&context, &members, false)
            .unwrap();
        assert!(crew.add_bot(&host, Difficulty::Normal, "Late").is_err());
        assert!(crew.remove_bot(&host).is_err());
        let mut wrong = context.clone();
        wrong.session[0] ^= 1;
        assert!(crew
            .migration_validate_members(&wrong, &members, false)
            .is_err());
        let players = members.iter().map(|m| m.player).collect();
        (crew, host, context, key, players)
    }
    fn armed_bot() -> (BotCrew, Context, decented_net::Keys, u64) {
        let (crew, _, context, key, players) = armed_crew(1);
        (crew, context, key, players[0])
    }
    /// The app calls `update` every frame whatever the arming state: on an
    /// armed crew it is a no-op (no panic, no bot driven, image unchanged).
    #[test]
    fn update_on_an_armed_crew_is_a_no_op() {
        let (mut crew, _host, _, _, players) = armed_crew(2);
        let before = crew.migration_checkpoint().unwrap();
        for now in [0, 16, 5_000, 60_000] {
            crew.update(now);
        }
        assert!(crew.migration_is_armed());
        assert_eq!(crew.bots.len(), players.len());
        assert_eq!(crew.migration_checkpoint().unwrap(), before);
    }
    #[test]
    fn complete_recovery_outbox_can_span_batches_without_partial_bot_adoption() {
        let (mut crew, context, key, player) = armed_bot();
        let marks = vec![Watermark {
            player,
            input: 0,
            output_ack: 0,
            retired: false,
        }];
        let mut seq = Sequencer::arm(context.clone(), vec![0], 0, marks.clone(), &key).unwrap();
        let payload = proto::encode(&ToClient::Pong {
            id: 1,
            client_t: 0,
            host_t: 0,
        })
        .unwrap();
        let mut records = vec![];
        for (index, count) in [(1, 256), (2, 1)] {
            let first = if index == 1 { 1 } else { 257 };
            let outputs = (first..first + count)
                .map(|sequence| Output {
                    recipient: player,
                    delivery: Delivery::Reliable,
                    sequence,
                    bytes: payload.clone(),
                })
                .collect();
            let token = seq
                .stage(seq.next(vec![index], 0, marks.clone(), outputs).unwrap())
                .unwrap();
            seq.install(token, &key).unwrap();
            records.extend(seq.publication().iter().cloned());
        }
        assert_eq!(records.len(), 257);
        let before = crew.migration_checkpoint().unwrap();
        let mut gap = records.clone();
        gap.remove(255);
        assert!(crew
            .migration_recovery_step(&context, player, 0, 400, &gap)
            .is_err());
        assert_eq!(crew.migration_checkpoint().unwrap(), before);
        let batch = crew
            .migration_recovery_step(&context, player, 0, 400, &records)
            .unwrap();
        assert!(batch.reliable.is_empty());
        assert_eq!(crew.migration_cuts().unwrap(), vec![(player, 257, 0)]);
        assert_eq!(crew.migration_security_clocks(), vec![400]);
        crew.migration_step(&context, player, 16, 416, &[], false)
            .unwrap();
        assert_eq!(crew.migration_security_clocks(), vec![416]);
    }

    fn certified_shard() -> (BotCrew, Context, u64, Vec<CertifiedOutput>) {
        let (mut crew, context, key, player) = armed_bot();
        let to = crew.bots[0].session.my_slot().unwrap();
        let from = 1 - to;
        let marks = vec![Watermark { player, input: 0, output_ack: 0, retired: false }];
        let mut seq = Sequencer::arm(context.clone(),vec![0],0,marks.clone(),&key).unwrap();
        let start = ToClient::Start(StartInfo {
            seed: 42, mode: twang_core::Mode::Party, slots: vec![0,1,2], start_at: 0,
            tunables: twang_core::Tunables::default(), handicaps: vec![10;3],
        });
        let e = twang_core::ShardExit {
            epoch:42, from, to, lane:(0,1), x:0.3, source:twang_core::RockSource::Ghost(2),
            placement:5, index:2, velocity:twang_core::Vec2::Y*2.2, power:1, secondary:true,
        };
        for (i,msg) in [start,ToClient::Shards { delivery: 1, chips:vec![e] }].iter().enumerate() {
            let outputs = vec![Output { recipient:player, delivery:Delivery::Reliable,
                sequence:i as u64+1, bytes:proto::encode(msg).unwrap() }];
            let token = seq.stage(seq.next(vec![i as u8+1],0,marks.clone(),outputs).unwrap()).unwrap();
            seq.install(token,&key).unwrap();
            crew.migration_step(&context,player,0,0,seq.publication(),false).unwrap();
        }
        (crew, context, player, seq.publication().to_vec())
    }

    #[test]
    fn shard_duplicate_recovery_as_it_flies_at_a_bots_band() {
        use twang_core::BandState;
        let (mut live, context, player, records) = certified_shard();
        let restore = |c: &BotCrew| {
            BotCrew::migration_restore(&c.migration_checkpoint().unwrap(),LoopClock::manual().0).unwrap().0
        };
        let mut replay = restore(&live);
        let mut popped = false;
        for tick in 1..=150u64 {
            let now = tick*1000/60;
            for c in [&mut live,&mut replay] {
                c.migration_step(&context,player,now,now,&[],false).unwrap();
            }
            let sim = live.bots[0].session.sim().unwrap();
            assert!(!matches!(sim.band_state(),BandState::Cooldown | BandState::Snapped));
            popped |= !sim.shard_pops().is_empty();
            // Announced, in flight, then spent on the band.
            if matches!(tick,20|60|100) {
                assert_eq!((tick == 20,tick == 60),(sim.shard_warnings().count() == 1,sim.chip_views().count() == 1));
                replay = restore(&replay);
                replay.migration_recovery_step(&context,player,now,now,&records).unwrap();
            }
            assert!(sim.shard_warnings().count() + sim.chip_views().count() <= 1);
            let other = &replay.bots[0];
            assert_eq!(crate::migration::encode_component(sim).unwrap(),
                crate::migration::encode_component(other.session.sim().unwrap()).unwrap());
            assert_eq!(crate::migration::encode_component(&live.bots[0].player).unwrap(),
                crate::migration::encode_component(&other.player).unwrap());
        }
        assert!(popped);
    }

    #[test]
    fn shard_certified_arrival_replay_preserves_warning_then_full_flight() {
        let (mut crew, context, player, records) = certified_shard();
        let field = crew.bots[0].session.asteroid_test_field();
        let h = field.tunables().sim_step;
        for _ in 0..35 { field.step(h); }
        assert_eq!(field.shard_warnings().count(),1);
        let bytes = crew.migration_checkpoint().unwrap();
        let (mut replay,_) = BotCrew::migration_restore(&bytes,LoopClock::manual().0).unwrap();
        replay.migration_step(&context,player,0,0,&records,true).unwrap();
        let mut seen = false;
        for tick in 0..165 {
            if tick == 60 {
                let image = replay.migration_checkpoint().unwrap();
                replay = BotCrew::migration_restore(&image,LoopClock::manual().0).unwrap().0;
            }
            let a = crew.bots[0].session.asteroid_test_field();
            let b = replay.bots[0].session.asteroid_test_field();
            assert_eq!(crate::migration::encode_component(a).unwrap(),crate::migration::encode_component(b).unwrap());
            assert!(b.shard_warnings().count() + b.chip_views().count() <= 1);
            seen |= b.chip_views().next().is_some();
            a.step(h);
            b.step(h);
        }
        assert!(seen && !replay.bots[0].session.sim().unwrap().shards_live());
    }

    /// Land balls 1 to 3 of one family on a narrow band and let them settle.
    fn hold_three(sim: &mut twang_core::FieldSim, x: f32) {
        use twang_core::Vec2;
        let half = Vec2::X * 0.08;
        let at = Vec2::new(x, 0.5);
        let h = sim.tunables().sim_step;
        let hands = twang_core::touches_for_ends(at - half, at + half, sim.tunables());
        for id in 1..=3 {
            sim.spawn_ball_at_family(id, 1, at + Vec2::Y * 0.05, -Vec2::Y, false, None);
            for _ in 0..15 {
                sim.set_touches(&hands);
                sim.step(h);
            }
        }
        assert_eq!(held(sim), 3);
    }
    fn held(sim: &twang_core::FieldSim) -> usize {
        sim.balls().iter().filter(|b| b.is_held()).count()
    }

    /// Each armed step copies the field through its image, and a takeover starts from one: the
    /// held balls, their shared charge and the release beside a wall all come through exactly.
    #[test]
    fn three_held_balls_and_their_release_survive_an_image_every_step() {
        use twang_core::{FieldEvent, Vec2};
        let layout = twang_core::layout_for(twang_core::Mode::Party, 0, &[1, 2], 3);
        let mut sim = twang_core::FieldSim::new(layout, twang_core::Tunables::default(), 0);
        sim.enable_match_asteroids();
        hold_three(&mut sim, 0.12);
        let image = |s: &twang_core::FieldSim| crate::migration::encode_component(s).unwrap();
        let mut copy: twang_core::FieldSim = crate::migration::decode_component(&image(&sim)).unwrap();
        assert_eq!((held(&copy), copy.band_view()), (3, sim.band_view()));
        let (h, mut w, mut fired, mut after) = (sim.tunables().sim_step, 0.16f32, 0, 0);
        while after < 60 {
            if sim.band_view().hold_charge > 0.5 || w > 0.16 {
                w = (w + 1.2 * h).min(0.4);
            }
            let hands = twang_core::touches_for_ends(Vec2::new(0.04, 0.5), Vec2::new(0.04 + w, 0.5), sim.tunables());
            sim.set_touches(&hands);
            copy.set_touches(&hands);
            let events = sim.step(h);
            assert_eq!(events, copy.step(h));
            assert!(!events.iter().any(|e| matches!(e, FieldEvent::Fused { .. } | FieldEvent::BandSnapped { .. })));
            assert_eq!(sim.validate_checkpoint(), Ok(()));
            assert_eq!(image(&sim), image(&copy));
            copy = crate::migration::decode_component(&image(&copy)).unwrap();
            fired += events.iter().filter(|e| matches!(e, FieldEvent::Fired { .. })).count();
            after += usize::from(fired > 0);
        }
        assert_eq!(fired, 3);
    }

    /// A bot holding three balls when the host changes: the phone that takes over carries on with
    /// all three and the same charge, and fires them together.
    #[test]
    fn a_bot_holding_three_balls_carries_on_after_a_host_change() {
        use twang_core::FieldEvent;
        let (mut crew, context, player, _) = certified_shard();
        {
            let bot = &mut crew.bots[0];
            let field = bot.session.asteroid_test_field();
            hold_three(field, 0.5);
            bot.player.take_up_band(field);
        }
        let restore = |c: &BotCrew| {
            BotCrew::migration_restore(&c.migration_checkpoint().unwrap(), LoopClock::manual().0).unwrap().0
        };
        let mut next = restore(&crew);
        let (was, now) = (crew.bots[0].session.sim().unwrap(), next.bots[0].session.sim().unwrap());
        assert_eq!((held(now), now.band_view()), (3, was.band_view()));
        assert!(now.band_view().hold_charge > 0.0);
        let mut volleys = vec![];
        for tick in 1..=90u64 {
            let t = tick * 1000 / 60;
            let batches = [&mut crew, &mut next].map(|c| c.migration_step(&context, player, t, t, &[], false).unwrap());
            assert_eq!(batches[0].events, batches[1].events);
            let fired = batches[1].events.iter()
                .filter(|e| matches!(e, crate::SessionEvent::Field(FieldEvent::Fired { .. }))).count();
            if fired > 0 {
                volleys.push(fired);
            }
            assert_eq!(crate::migration::encode_component(crew.bots[0].session.sim().unwrap()).unwrap(),
                crate::migration::encode_component(next.bots[0].session.sim().unwrap()).unwrap());
            if tick % 7 == 0 {
                next = restore(&next);
            }
        }
        assert_eq!(volleys.first(), Some(&3), "all three in one release");
    }

    #[test]
    fn certified_bot_arrival_and_original_followup_survive_checkpoint_and_lost_ack() {
        let (original, context, key, player) = armed_bot();
        let original_bytes = original.migration_checkpoint().unwrap();
        let (mut staged, _) =
            BotCrew::migration_restore(&original_bytes, LoopClock::manual().0).unwrap();
        let slot = staged.bots[0].session.my_slot().unwrap();
        let other = if slot == 0 { 1 } else { 0 };
        let tunables = twang_core::Tunables::default();
        let ball = twang_core::hole_id(1);
        let start = ToClient::Start(StartInfo {
            seed: 42,
            mode: twang_core::Mode::Duel,
            slots: vec![0, 1],
            start_at: 0,
            tunables: tunables.clone(),
            handicaps: vec![10, 10],
        });
        let entry = twang_core::BallEntry::from_hole(
            ball,
            1,
            twang_core::Vec2::new(0.4, 1.5),
            twang_core::Vec2::new(0.3, 1.2),
            false,
            Some(other),
            &tunables,
        );
        let arrival = ToClient::BallEnter {
            entry,
            from: Some(other),
            arrive_at: 0,
            lane: None,
        };
        let marks = vec![Watermark {
            player,
            input: 0,
            output_ack: 0,
            retired: false,
        }];
        let mut seq = Sequencer::arm(context.clone(), vec![0], 0, marks.clone(), &key).unwrap();
        let at = twang_core::Vec2::new(0.5, 1.25);
        let placement = ToClient::BumperPlaced { epoch: 42, serial: 1, by: other, pos: at };
        let outputs = [start, arrival, placement]
            .iter()
            .enumerate()
            .map(|(i, m)| Output {
                recipient: player,
                delivery: Delivery::Reliable,
                sequence: i as u64 + 1,
                bytes: proto::encode(m).unwrap(),
            })
            .collect();
        let token = seq
            .stage(seq.next(vec![1], 0, marks.clone(), outputs).unwrap())
            .unwrap();
        seq.install(token, &key).unwrap();
        let batch = staged
            .migration_step(&context, player, 0, 0, seq.publication(), false)
            .unwrap();
        assert!(batch
            .events
            .iter()
            .any(|e| matches!(e,crate::SessionEvent::BallArrived{ball:b} if *b==ball)));
        let pending = staged.migration_pending(player).unwrap();
        assert_eq!(pending.iter().filter(|(_,b)|matches!(proto::decode::<ToHost>(b),Ok(ToHost::BallArrived{ball:b,..}) if b==ball)).count(),1);
        assert_eq!(
            original.migration_checkpoint().unwrap(),
            original_bytes,
            "private staging cannot modify the live crew"
        );
        // Stage a real break between deliveries, then replay the certified
        // placement after restoring. The spent ghost must not come back.
        let sim = staged.bots[0].session.asteroid_test_field();
        assert_eq!((sim.bumpers().len(), sim.placed_hp(1)), (1, 5));
        sim.spawn_ball_at(123, at - twang_core::Vec2::Y * 0.09, twang_core::Vec2::Y * 4.8, None);
        sim.step(tunables.sim_step);
        assert_eq!(sim.chip_views().count(), 5);
        assert!(sim.bumpers().is_empty());
        let committed = staged.migration_checkpoint().unwrap();
        let mut old = committed.clone();
        old[0] = 15;
        assert!(BotCrew::migration_restore(&old, LoopClock::manual().0).is_err());
        let (mut recovered, _) =
            BotCrew::migration_restore(&committed, LoopClock::manual().0).unwrap();
        assert_eq!(recovered.migration_checkpoint().unwrap(), committed);
        let field =
            crate::migration::encode_component(recovered.bots[0].session.sim().unwrap()).unwrap();
        let controller = crate::migration::encode_component(&recovered.bots[0].player).unwrap();
        let replay = recovered
            .migration_step(&context, player, 0, 0, seq.publication(), true)
            .unwrap();
        assert!(replay.reliable.is_empty());
        assert_eq!(recovered.migration_pending(player).unwrap(), pending);
        assert_eq!(
            crate::migration::encode_component(recovered.bots[0].session.sim().unwrap()).unwrap(),
            field
        );
        assert_eq!(
            crate::migration::encode_component(&recovered.bots[0].player).unwrap(),
            controller
        );
        assert_eq!(
            recovered.migration_cuts().unwrap(),
            vec![(player, 3, pending.last().map_or(0, |p| p.0))]
        );
        recovered
            .migration_acknowledge(&context, seq.receipt())
            .unwrap();
        assert_eq!(
            recovered.migration_pending(player).unwrap(),
            pending,
            "transport delivery cannot prune an uncommitted input"
        );
        // Run copies side by side through the rest of the flight, including
        // a newly placed target in the path of a real shard.
        let mut a = staged.bots[0].session.sim().unwrap().clone();
        let mut b = recovered.bots[0].session.sim().unwrap().clone();
        let v = a.chip_views().next().unwrap().velocity.normalize();
        for field in [&mut a, &mut b] {
            assert!(!field.place_ordered(42, 1, other, at));
            assert!(field.place_ordered(42, 2, other, at + v * 0.20));
            field.remove_ball(123);
        }
        for _ in 0..48 {
            a.step(tunables.sim_step);
            b.step(tunables.sim_step);
            assert_eq!(crate::migration::encode_component(&a).unwrap(),
                       crate::migration::encode_component(&b).unwrap());
        }
        assert!(b.bumpers().is_empty());
        let mut ack = marks;
        ack[0].input = pending.last().unwrap().0;
        ack[0].output_ack = 3;
        let token = seq
            .stage(seq.next(vec![2], 0, ack, vec![]).unwrap())
            .unwrap();
        seq.install(token, &key).unwrap();
        recovered
            .migration_acknowledge(&context, seq.receipt())
            .unwrap();
        assert!(recovered.migration_pending(player).unwrap().is_empty());
    }
    #[test]
    fn wrong_proofs_missing_streams_and_input_pressure_leave_complete_bot_unchanged() {
        let (mut crew, context, key, player) = armed_bot();
        let original = crew.migration_checkpoint().unwrap();
        let mut seq = Sequencer::arm(
            context.clone(),
            vec![0],
            0,
            vec![Watermark {
                player,
                input: 0,
                output_ack: 0,
                retired: false,
            }],
            &key,
        )
        .unwrap();
        let bytes = proto::encode(&ToClient::Lobby(crate::LobbyView {
            room_name: "Room".into(),
            players: vec![],
            pending: vec![],
            host_slot: None,
        }))
        .unwrap();
        let outputs = vec![
            Output {
                recipient: player,
                delivery: Delivery::Reliable,
                sequence: 1,
                bytes: bytes.clone(),
            },
            Output {
                recipient: player,
                delivery: Delivery::Reliable,
                sequence: 2,
                bytes,
            },
        ];
        let token = seq
            .stage(
                seq.next(vec![1], 0, seq.receipt().watermarks.clone(), outputs)
                    .unwrap(),
            )
            .unwrap();
        seq.install(token, &key).unwrap();
        assert!(crew
            .migration_step(&context, player, 0, 0, &seq.publication()[1..], false)
            .is_err());
        assert_eq!(crew.migration_checkpoint().unwrap(), original);
        let mut corrupt = seq.publication()[0].clone();
        corrupt.output.bytes.push(0);
        assert!(crew
            .migration_step(&context, player, 0, 0, &[corrupt], false)
            .is_err());
        assert_eq!(crew.migration_checkpoint().unwrap(), original);
        assert!(crew
            .migration_step(&context, player, 1, 1, &[], true)
            .is_err());
        assert_eq!(crew.migration_checkpoint().unwrap(), original);
        let mut full = IntentJournal::default();
        full.append_batch(&vec![vec![]; MAX_JOURNAL_RECORDS])
            .unwrap();
        crew.bots[0].fray.as_mut().unwrap().intents = full.checkpoint().unwrap();
        let original = crew.migration_checkpoint().unwrap();
        // The normal clock generates a reliable ping, whose original payload
        // must fit before adopting a new controller/client step.
        assert!(crew
            .migration_step(&context, player, 1000, 1000, &[], false)
            .is_err());
        assert_eq!(crew.migration_checkpoint().unwrap(), original);
    }
    #[test]
    fn aggregate_crew_pressure_rejects_a_locally_valid_step_before_adoption() {
        let (mut crew, _host, context, _, players) = armed_crew(4);
        fn journal_bytes(size: usize) -> Vec<u8> {
            let mut journal = IntentJournal::default();
            journal
                .append_batch(
                    &vec![0; size]
                        .chunks(1024)
                        .map(|b| b.to_vec())
                        .collect::<Vec<_>>(),
                )
                .unwrap();
            journal.checkpoint().unwrap()
        }
        for bot in &mut crew.bots[..3] {
            bot.fray.as_mut().unwrap().intents = journal_bytes(MAX_JOURNAL_BYTES);
        }
        let mut low = 0;
        let mut high = MAX_JOURNAL_BYTES;
        while low < high {
            let middle = (low + high).div_ceil(2);
            crew.bots[3].fray.as_mut().unwrap().intents = journal_bytes(middle);
            if crew.migration_checkpoint().is_ok() {
                low = middle;
            } else {
                high = middle - 1;
            }
        }
        crew.bots[3].fray.as_mut().unwrap().intents = journal_bytes(low);
        assert!(low > 200_000 && low < MAX_JOURNAL_BYTES - 1024);
        let before = crew.migration_checkpoint().unwrap();
        assert!(before.len() > MAX_IMAGE - 32);
        assert!(matches!(
            crew.migration_step(&context, players[3], 1000, 1000, &[], false),
            Err(Error::Bounds)
        ));
        assert_eq!(crew.migration_checkpoint().unwrap(), before);
    }
    #[test]
    fn every_armed_bot_must_reach_the_complete_runner_clock_boundary() {
        let (mut crew, host, context, _, players) = armed_crew(2);
        crate::migration::checkpoint_runner(&host, &crew, crate::migration::RunnerLayout::Loopback)
            .unwrap();
        let (binding, bytes) = crate::migration::checkpoint(&host).unwrap();
        let mut next =
            crate::migration::restore(&bytes, &binding, crate::migration::null_host(), None, None)
                .unwrap();
        next.update(16);
        crew.migration_step(&context, players[0], 16, 16, &[], false)
            .unwrap();
        assert!(crate::migration::checkpoint_runner(
            &next,
            &crew,
            crate::migration::RunnerLayout::Loopback
        )
        .is_err());
        crew.migration_step(&context, players[1], 16, 16, &[], false)
            .unwrap();
        let (binding, bytes) = crate::migration::checkpoint_runner(
            &next,
            &crew,
            crate::migration::RunnerLayout::Loopback,
        )
        .unwrap();
        let restored = crate::migration::restore_runner(
            &bytes,
            &binding,
            crate::migration::null_host(),
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            crate::migration::checkpoint_runner(
                &restored.authority,
                &restored.bots,
                restored.layout
            )
            .unwrap()
            .1,
            bytes
        );
    }
    #[test]
    fn canonical_bot_journals_cannot_skip_unhandled_originals_or_ack_beyond_the_commit() {
        let (mut crew, _host, _context, _, players) = armed_crew(1);
        let player = players[0];
        let marks = vec![Watermark {
            player,
            input: 0,
            output_ack: 0,
            retired: false,
        }];
        let histories = std::collections::BTreeMap::from([(player, HandledInputs::default())]);
        let mut forged = IntentJournal::default();
        for _ in 0..2 {
            let ids = forged.append_batch(&vec![vec![1]; 500]).unwrap();
            forged.acknowledge(*ids.last().unwrap()).unwrap();
        }
        crew.bots[0].fray.as_mut().unwrap().intents = forged.checkpoint().unwrap();
        let canonical = crew.migration_checkpoint().unwrap();
        let (restored, _) = BotCrew::migration_restore(&canonical, LoopClock::manual().0).unwrap();
        assert_eq!(restored.migration_checkpoint().unwrap(), canonical);
        assert_eq!(
            restored.migration_validate_inputs(&marks, &histories),
            Err(Error::Conflict)
        );
    }
}
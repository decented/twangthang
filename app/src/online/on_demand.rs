//! My Signet's main relay connection, opened when it is first used.
//!
//! `Signet` asks for that connection as soon as it is opened, signed in or
//! not. Nothing uses it before a sign-in starts, so a player who never signs
//! in should not be dialling relays at every launch: here the relays are
//! dialled at the first request instead. Its other connections (the inbox, a
//! signer, one attempt at a sign-in) are asked for when they are needed, and
//! are passed straight through.

use std::sync::{Arc, Mutex, PoisonError, Weak};

use decented_signet::relay::{Connector, PublishAck, Relay, Subscription};
use nostr::{Event, Filter};

/// Wraps the real [`Connector`]; its main connections dial on first use.
pub struct OnDemand {
    inner: Arc<dyn Connector>,
    /// The latest main connection (one per open `Signet`).
    main: Mutex<Weak<Main>>,
}

impl OnDemand {
    pub fn new(inner: Arc<dyn Connector>) -> Arc<OnDemand> {
        Arc::new(OnDemand { inner, main: Mutex::new(Weak::new()) })
    }

    /// The main connection has been dialled and not closed since.
    pub fn is_open(&self) -> bool {
        self.main().is_some_and(|m| m.line().is_some())
    }

    /// Close the main connection. The next use dials again.
    pub fn close(&self) {
        if let Some(m) = self.main() {
            *m.line() = None;
        }
    }

    fn main(&self) -> Option<Arc<Main>> {
        self.main.lock().unwrap_or_else(PoisonError::into_inner).upgrade()
    }
}

impl Connector for OnDemand {
    fn connect(&self, urls: &[String]) -> Arc<dyn Relay> {
        self.inner.connect(urls)
    }

    fn connect_main(&self, urls: &[String]) -> Arc<dyn Relay> {
        let main = Arc::new(Main { connector: self.inner.clone(), urls: urls.to_vec(), line: Mutex::new(None) });
        *self.main.lock().unwrap_or_else(PoisonError::into_inner) = Arc::downgrade(&main);
        main
    }
}

struct Main {
    connector: Arc<dyn Connector>,
    urls: Vec<String>,
    line: Mutex<Option<Arc<dyn Relay>>>,
}

impl Main {
    fn line(&self) -> std::sync::MutexGuard<'_, Option<Arc<dyn Relay>>> {
        self.line.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn dialled(&self) -> Arc<dyn Relay> {
        self.line().get_or_insert_with(|| self.connector.connect_main(&self.urls)).clone()
    }
}

impl Relay for Main {
    fn publish(&self, ev: &Event) {
        self.dialled().publish(ev);
    }

    fn publish_acked(&self, ev: &Event) -> PublishAck {
        self.dialled().publish_acked(ev)
    }

    fn subscribe(&self, filters: Vec<Filter>) -> Subscription {
        self.dialled().subscribe(filters)
    }

    fn urls(&self) -> Vec<String> {
        self.urls.clone()
    }

    fn fallback_ready(&self) -> bool {
        self.line().as_ref().is_some_and(|l| l.fallback_ready())
    }

    /// Nothing dialled, nothing to dial again.
    fn reconnect(&self) {
        if let Some(l) = self.line().as_ref() {
            l.reconnect();
        }
    }
}

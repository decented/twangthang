// Instanced SDF shapes + the nebula background. Output is linear HDR,
// premultiplied; blend = (One, OneMinusSrcAlpha). An instance with
// additive = 1 writes alpha 0 and so adds light.

struct Globals {
    screen: vec2<f32>,   // logical points
    ppp: f32,            // physical pixels per point
    time: f32,
    nebula: vec4<f32>,   // x: drift, y: brightness, z: star streak, w: unused
};

@group(0) @binding(0) var<uniform> g: Globals;

// ---------------------------------------------------------------- background

struct BgOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_bg(@builtin(vertex_index) vi: u32) -> BgOut {
    let x = f32((vi << 1u) & 2u);
    let y = f32(vi & 2u);
    var o: BgOut;
    o.pos = vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
    o.uv = vec2<f32>(x, y);
    return o;
}

fn hash2(p: vec2<f32>) -> f32 {
    let q = fract(p * vec2<f32>(123.34, 456.21));
    let r = q + dot(q, q + 45.32);
    return fract(r.x * r.y);
}

fn vnoise(p: vec2<f32>) -> f32 {
    let i = floor(p);
    let f = fract(p);
    let u = f * f * (3.0 - 2.0 * f);
    let a = hash2(i);
    let b = hash2(i + vec2<f32>(1.0, 0.0));
    let c = hash2(i + vec2<f32>(0.0, 1.0));
    let d = hash2(i + vec2<f32>(1.0, 1.0));
    return mix(mix(a, b, u.x), mix(c, d, u.x), u.y);
}

fn fbm(p0: vec2<f32>) -> f32 {
    var p = p0;
    var v = 0.0;
    var amp = 0.5;
    for (var i = 0; i < 5; i = i + 1) {
        v = v + amp * vnoise(p);
        p = mat2x2<f32>(1.6, 1.2, -1.2, 1.6) * p + vec2<f32>(3.1, 1.7);
        amp = amp * 0.5;
    }
    return v;
}

@fragment
fn fs_bg(in: BgOut) -> @location(0) vec4<f32> {
    let aspect = g.screen.x / max(g.screen.y, 1.0);
    let p = vec2<f32>(in.uv.x * aspect, in.uv.y) * 2.2;
    let t = g.time * 0.012 + g.nebula.x;
    // Domain-warped fbm for wispy nebula.
    let w = vec2<f32>(fbm(p + vec2<f32>(0.0, t)), fbm(p + vec2<f32>(5.2, 1.3 - t)));
    let n1 = fbm(p * 0.9 + w * 1.4 + vec2<f32>(t * 0.5, 0.0));
    let n2 = fbm(p * 1.3 - w * 1.1 + vec2<f32>(8.3, 2.8 + t));
    let base = vec3<f32>(0.0015, 0.0018, 0.0048);           // #05060f
    let violet = vec3<f32>(0.075, 0.018, 0.16);
    let teal = vec3<f32>(0.004, 0.06, 0.075);
    let magenta = vec3<f32>(0.09, 0.008, 0.05);
    // Violet upper-left, teal lower-right; both faint.
    let gv = smoothstep(0.38, 0.85, n1) * (1.15 - in.uv.y * 0.55) * (1.1 - in.uv.x * 0.4);
    let gt = smoothstep(0.42, 0.9, n2) * (0.45 + in.uv.y * 0.75);
    let gm = smoothstep(0.62, 0.95, n1 * n2 * 1.9) * 0.6;
    var col = base + violet * gv + teal * gt + magenta * gm;
    col = col * g.nebula.y;
    // Gentle vignette.
    let d = in.uv - vec2<f32>(0.5, 0.5);
    col = col * (1.0 - 0.55 * dot(d, d));
    return vec4<f32>(col, 1.0);
}

// ---------------------------------------------------------------- shapes

struct Inst {
    @location(0) a: vec2<f32>,
    @location(1) b: vec2<f32>,
    @location(2) color: vec4<f32>,
    @location(3) params: vec4<f32>,   // radius, thick, soft, additive
    @location(4) kind: u32,
    @location(5) color_b: vec3<f32>,
};

struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) p: vec2<f32>,
    @location(1) @interpolate(flat) a: vec2<f32>,
    @location(2) @interpolate(flat) b: vec2<f32>,
    @location(3) @interpolate(flat) color: vec4<f32>,
    @location(4) @interpolate(flat) params: vec4<f32>,
    @location(5) @interpolate(flat) kind: u32,
    @location(6) @interpolate(flat) color_b: vec3<f32>,
};

@vertex
fn vs_shape(@builtin(vertex_index) vi: u32, inst: Inst) -> VOut {
    let corner = vec2<f32>(f32(vi & 1u), f32((vi >> 1u) & 1u));
    let r = inst.params.x;
    let thick = inst.params.y;
    let soft = inst.params.z;
    let px = 2.0 / g.ppp;
    var lo = inst.a;
    var hi = inst.a;
    switch inst.kind {
        case 2u: {
            let e = r + soft + px;
            lo = min(inst.a, inst.b) - vec2<f32>(e);
            hi = max(inst.a, inst.b) + vec2<f32>(e);
        }
        case 3u: {
            let e = r * 1.7 + px;
            lo = min(inst.a, inst.b) - vec2<f32>(e);
            hi = max(inst.a, inst.b) + vec2<f32>(e);
        }
        case 4u, 5u: {
            let e = inst.b + vec2<f32>(thick + soft + px);
            lo = inst.a - e;
            hi = inst.a + e;
        }
        case 10u: {
            let e = r * 1.15 + px;
            lo = inst.a - vec2<f32>(e);
            hi = inst.a + vec2<f32>(e);
        }
        default: {
            let e = r + thick + soft + px;
            lo = inst.a - vec2<f32>(e);
            hi = inst.a + vec2<f32>(e);
        }
    }
    let p = mix(lo, hi, corner);
    var o: VOut;
    o.pos = vec4<f32>(p.x / g.screen.x * 2.0 - 1.0, 1.0 - p.y / g.screen.y * 2.0, 0.0, 1.0);
    o.p = p;
    o.a = inst.a;
    o.b = inst.b;
    o.color = inst.color;
    o.params = inst.params;
    o.kind = inst.kind;
    o.color_b = inst.color_b;
    return o;
}

fn fill(d: f32, w: f32) -> f32 {
    return clamp(0.5 - d / w, 0.0, 1.0);
}

// Distance to segment a..b; `flat` = butt caps. Returns (distance, along-coverage).
fn seg(p: vec2<f32>, a: vec2<f32>, b: vec2<f32>, flat_caps: bool, px: f32) -> vec2<f32> {
    let pa = p - a;
    let ba = b - a;
    let l2 = max(dot(ba, ba), 1e-8);
    let h = dot(pa, ba) / l2;
    if (flat_caps) {
        let len = sqrt(l2);
        let t = h * len;
        let along = clamp(min(t, len - t) / px + 0.5, 0.0, 1.0);
        return vec2<f32>(length(pa - ba * h), along);
    }
    return vec2<f32>(length(pa - ba * clamp(h, 0.0, 1.0)), 1.0);
}

fn sd_round_box(p: vec2<f32>, half: vec2<f32>, r: f32) -> f32 {
    let rr = min(r, min(half.x, half.y));
    let q = abs(p) - half + vec2<f32>(rr);
    return length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - rr;
}

fn sd_hex(p0: vec2<f32>, r: f32) -> f32 {
    let k = vec3<f32>(-0.866025404, 0.5, 0.577350269);
    var q = abs(p0);
    q = q - 2.0 * min(dot(k.xy, q), 0.0) * k.xy;
    q = q - vec2<f32>(clamp(q.x, -k.z * r, k.z * r), r);
    return length(q) * sign(q.y);
}

@fragment
fn fs_shape(in: VOut) -> @location(0) vec4<f32> {
    let px = 1.0 / g.ppp;
    let r = in.params.x;
    let thick = in.params.y;
    let w = max(in.params.z, px);
    var cov = 0.0;
    var col = in.color.rgb;
    switch in.kind {
        case 0u: {
            cov = fill(length(in.p - in.a) - r, w);
        }
        case 1u: {
            cov = fill(abs(length(in.p - in.a) - r) - thick * 0.5, w);
        }
        case 2u: {
            let s = seg(in.p, in.a, in.b, thick > 0.5, px);
            cov = fill(s.x - r, w) * s.y;
        }
        case 3u: {
            let s = seg(in.p, in.a, in.b, thick > 0.5, px);
            let x = s.x / max(r, 1e-3);
            cov = exp(-3.0 * x * x) * s.y;
        }
        case 4u: {
            cov = fill(sd_round_box(in.p - in.a, in.b, r), w);
        }
        case 5u: {
            cov = fill(abs(sd_round_box(in.p - in.a, in.b, r)) - thick * 0.5, w);
        }
        case 6u: {
            // Shaded sphere lit from the upper left, with a coloured rim.
            let q = (in.p - in.a) / max(r, 1e-3);
            let dd = length(q);
            cov = fill((dd - 1.0) * r, w);
            let nz = sqrt(max(1.0 - dd * dd, 0.0));
            let n = vec3<f32>(q.x, q.y, nz);
            let l = normalize(vec3<f32>(-0.55, -0.65, 0.55));
            let diff = max(dot(n, l), 0.0);
            let spec = pow(max(dot(reflect(-l, n), vec3<f32>(0.0, 0.0, 1.0)), 0.0), 24.0);
            let rim = pow(1.0 - nz, 2.5);
            let bands = 0.85 + 0.15 * sin(q.y * 9.0 + q.x * 2.0);
            col = in.color.rgb * (0.03 + 0.42 * diff * bands) + vec3<f32>(spec * 0.35) + in.color.rgb * rim * 1.8;
        }
        case 7u: {
            // Accretion disc: spiral arms around a dark core.
            let q = (in.p - in.a) / max(r, 1e-3);
            let dd = length(q);
            let ang = atan2(q.y, q.x);
            let phase = thick;
            let arms = 0.5 + 0.5 * sin(ang * 3.0 - dd * 9.0 + phase);
            let body = smoothstep(0.18, 0.42, dd) * (1.0 - smoothstep(0.62, 1.0, dd));
            let lip = exp(-pow((dd - 0.3) / 0.06, 2.0)) * 1.4;
            cov = body * (0.25 + 0.75 * arms * arms) + lip;
            cov = cov * (1.0 - smoothstep(0.97, 1.0, dd));
        }
        case 8u: {
            cov = fill(abs(sd_hex(in.p - in.a, r)) - thick * 0.5, w);
        }
        case 9u: {
            // Two-tone disc: `b` is the unit direction of travel, `thick` the blend width
            // as a fraction of the diameter. Left of travel (y down) is `color`, right is `color_b`.
            let q = in.p - in.a;
            cov = fill(length(q) - r, w);
            let side = dot(q, vec2<f32>(in.b.y, -in.b.x)) / max(r, 1e-3);
            let half_blend = max(thick, 1e-3);
            col = mix(in.color.rgb, in.color_b, 1.0 - smoothstep(-half_blend, half_blend, side));
        }
        case 10u: {
            // A rock: faceted silhouette with an independent outer bound.
            let q0 = (in.p - in.a) / max(r, 1e-3);
            let turn = in.b.x;
            let seed = in.b.y;
            let q = vec2<f32>(q0.x * cos(turn) + q0.y * sin(turn), q0.y * cos(turn) - q0.x * sin(turn));
            var d = length(q0) - 1.09;
            for (var i = 0; i < 9; i = i + 1) {
                let k = f32(i);
                let ang = (k + 0.5 * hash2(vec2<f32>(k + 1.7, seed + 3.1))) * 0.6981317;
                let reach = 0.79 + 0.23 * hash2(vec2<f32>(k + 8.3, seed + 0.7));
                d = max(d, dot(q, vec2<f32>(cos(ang), sin(ang))) - reach);
            }
            cov = fill(d * r, w);
            let tint = mix(in.color.rgb, in.color_b, smoothstep(-0.5, 0.5, q0.x));
            let grain = vnoise(q * 9.0 + vec2<f32>(seed + 5.0, 2.0));
            let light = clamp(0.5 - 0.35 * q0.x - 0.5 * q0.y, 0.0, 1.0);
            let stone = mix(vec3<f32>(0.035, 0.029, 0.05), tint, 0.13);
            let aa = 1.4 * px / max(r, 1e-3);
            let rim = smoothstep(-0.09 - aa, 0.0, d);
            col = stone * (0.42 + light + 0.5 * grain) + tint * rim * 0.76 * thick;
        }
        case 11u: {
            // Five uneven edges, a lit fracture plane and a dark broken face.
            // Rotation is local to the chip, independent of its trajectory.
            let p = (in.p - in.a) / max(r, 1e-3);
            let axis = vec2<f32>(cos(in.b.x), sin(in.b.x));
            let q = vec2<f32>(dot(p, axis), dot(p, vec2<f32>(-axis.y, axis.x)));
            let cut = in.b.y * 0.16;
            let a = max(dot(q, vec2<f32>(0.79, -0.61)) - 0.57, q.y - 0.57 + cut);
            let b = max(dot(q, vec2<f32>(-0.96, -0.28)) - 0.67, -q.y - 0.72 + cut);
            let d = max(max(a, b), dot(q, vec2<f32>(0.72, 0.69)) - 0.64);
            cov = fill(d * r, w);
            let edge = smoothstep(-0.34, -0.03, d);
            let face = select(0.43, 0.88, q.y < q.x * 0.55 - cut);
            col = in.color.rgb * (face + 0.58 * edge);
        }
        default: {
            cov = 0.0;
        }
    }
    let a = in.color.a * cov;
    return vec4<f32>(col * a, a * (1.0 - in.params.w));
}

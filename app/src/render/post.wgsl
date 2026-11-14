// Bloom (prefilter, separable blur, downsample) and the final composite.

struct Post {
    texel: vec2<f32>,    // 1 / source size
    dir: vec2<f32>,      // blur direction (texels); composite: x = 1 for a non-sRGB target
    params: vec4<f32>,   // prefilter: threshold, knee; composite: bloom, exposure, time, vignette
    flash: vec4<f32>,    // composite: additive screen flash (rgb, strength)
};

@group(0) @binding(0) var src: texture_2d<f32>;
@group(0) @binding(1) var samp: sampler;
@group(0) @binding(2) var<uniform> u: Post;

struct FsIn {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_full(@builtin(vertex_index) vi: u32) -> FsIn {
    let x = f32((vi << 1u) & 2u);
    let y = f32(vi & 2u);
    var o: FsIn;
    o.pos = vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
    o.uv = vec2<f32>(x, y);
    return o;
}

// 13-tap downsample (CoD: AW style) with a soft-knee threshold.
fn down13(uv: vec2<f32>) -> vec3<f32> {
    let t = u.texel;
    let a = textureSample(src, samp, uv + t * vec2<f32>(-2.0, -2.0)).rgb;
    let b = textureSample(src, samp, uv + t * vec2<f32>(0.0, -2.0)).rgb;
    let c = textureSample(src, samp, uv + t * vec2<f32>(2.0, -2.0)).rgb;
    let d = textureSample(src, samp, uv + t * vec2<f32>(-2.0, 0.0)).rgb;
    let e = textureSample(src, samp, uv).rgb;
    let f = textureSample(src, samp, uv + t * vec2<f32>(2.0, 0.0)).rgb;
    let g2 = textureSample(src, samp, uv + t * vec2<f32>(-2.0, 2.0)).rgb;
    let h = textureSample(src, samp, uv + t * vec2<f32>(0.0, 2.0)).rgb;
    let i = textureSample(src, samp, uv + t * vec2<f32>(2.0, 2.0)).rgb;
    let j = textureSample(src, samp, uv + t * vec2<f32>(-1.0, -1.0)).rgb;
    let k = textureSample(src, samp, uv + t * vec2<f32>(1.0, -1.0)).rgb;
    let l = textureSample(src, samp, uv + t * vec2<f32>(-1.0, 1.0)).rgb;
    let m = textureSample(src, samp, uv + t * vec2<f32>(1.0, 1.0)).rgb;
    var o = e * 0.125;
    o = o + (a + c + g2 + i) * 0.03125;
    o = o + (b + d + f + h) * 0.0625;
    o = o + (j + k + l + m) * 0.125;
    return o;
}

@fragment
fn fs_prefilter(in: FsIn) -> @location(0) vec4<f32> {
    let c = down13(in.uv);
    let br = max(c.r, max(c.g, c.b));
    let th = u.params.x;
    let knee = u.params.y;
    var soft = clamp(br - th + knee, 0.0, 2.0 * knee);
    soft = soft * soft / (4.0 * knee + 1e-4);
    let contrib = max(soft, br - th) / max(br, 1e-4);
    return vec4<f32>(c * contrib, 1.0);
}

@fragment
fn fs_down(in: FsIn) -> @location(0) vec4<f32> {
    return vec4<f32>(down13(in.uv), 1.0);
}

// 9-tap gaussian using linear sampling (5 fetches).
@fragment
fn fs_blur(in: FsIn) -> @location(0) vec4<f32> {
    let o1 = 1.3846153846;
    let o2 = 3.2307692308;
    let d = u.dir * u.texel;
    var c = textureSample(src, samp, in.uv).rgb * 0.2270270270;
    c = c + textureSample(src, samp, in.uv + d * o1).rgb * 0.3162162162;
    c = c + textureSample(src, samp, in.uv - d * o1).rgb * 0.3162162162;
    c = c + textureSample(src, samp, in.uv + d * o2).rgb * 0.0702702703;
    c = c + textureSample(src, samp, in.uv - d * o2).rgb * 0.0702702703;
    return vec4<f32>(c, 1.0);
}

// Composite: scene + three bloom levels, tonemap, flash, dither.
@group(1) @binding(0) var bloom1: texture_2d<f32>;
@group(1) @binding(1) var bloom2: texture_2d<f32>;
@group(1) @binding(2) var bloom3: texture_2d<f32>;

fn aces(x: vec3<f32>) -> vec3<f32> {
    let a = 2.51;
    let b = 0.03;
    let c = 2.43;
    let d = 0.59;
    let e = 0.14;
    return clamp((x * (a * x + b)) / (x * (c * x + d) + e), vec3<f32>(0.0), vec3<f32>(1.0));
}

fn hash(p: vec2<f32>) -> f32 {
    return fract(sin(dot(p, vec2<f32>(12.9898, 78.233))) * 43758.5453);
}

fn to_srgb(c: vec3<f32>) -> vec3<f32> {
    return select(1.055 * pow(c, vec3<f32>(1.0 / 2.4)) - 0.055, c * 12.92, c <= vec3<f32>(0.0031308));
}

fn to_linear(c: vec3<f32>) -> vec3<f32> {
    return select(pow((c + 0.055) / 1.055, vec3<f32>(2.4)), c / 12.92, c <= vec3<f32>(0.04045));
}

@fragment
fn fs_composite(in: FsIn) -> @location(0) vec4<f32> {
    let scene = textureSample(src, samp, in.uv).rgb;
    let b1 = textureSample(bloom1, samp, in.uv).rgb;
    let b2 = textureSample(bloom2, samp, in.uv).rgb;
    let b3 = textureSample(bloom3, samp, in.uv).rgb;
    let bloom = b1 * 0.55 + b2 * 0.65 + b3 * 0.8;
    var c = scene + bloom * u.params.x;
    c = c + u.flash.rgb * u.flash.a;
    c = aces(c * u.params.y);
    // Vignette toward the edges (after tonemap, so it never crushes glows to grey).
    let d = in.uv - vec2<f32>(0.5, 0.5);
    c = c * (1.0 - u.params.w * dot(d, d) * 1.6);
    // Dither in sRGB space to break up banding in the dark gradients.
    var s = to_srgb(c);
    s = s + (hash(in.pos.xy + vec2<f32>(u.params.z * 7.0, 0.0)) - 0.5) / 255.0;
    s = clamp(s, vec3<f32>(0.0), vec3<f32>(1.0));
    if (u.dir.x > 0.5) {
        // Non-sRGB output target: write the encoded value directly.
        return vec4<f32>(s, 1.0);
    }
    return vec4<f32>(to_linear(clamp(s, vec3<f32>(0.0), vec3<f32>(1.0))), 1.0);
}

// Bilinear upscale of the reduced-resolution nebula into the scene.
@fragment
fn fs_blit(in: FsIn) -> @location(0) vec4<f32> {
    // params.x: nebula brightness (the texture is stored at brightness 1).
    return vec4<f32>(textureSample(src, samp, in.uv).rgb * u.params.x, 1.0);
}

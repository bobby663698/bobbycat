// SPDX-License-Identifier: AGPL-3.0-or-later
struct Params { strength: f32 }

fn effect(uv: vec2<f32>) -> vec4<f32> {
    let c = sample(uv);
    let y = dot(c.rgb, vec3<f32>(0.2126, 0.7152, 0.0722));
    let rgb = mix(vec3<f32>(0.03, 0.02, 0.19), vec3<f32>(0.73, 0.85, 1.0), y);
    return vec4<f32>(mix(c.rgb, rgb, params.strength), c.a);
}

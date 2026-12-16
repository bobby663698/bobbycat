// SPDX-License-Identifier: AGPL-3.0-or-later
struct Params { strength: f32 }

fn effect(uv: vec2<f32>) -> vec4<f32> {
    let c = sample(uv);
    let y = dot(c.rgb, vec3<f32>(0.2126, 0.7152, 0.0722));
    // Keep the SDR print curve, carrying light above paper white through.
    let paper = clamp((y - 0.2) * 1.6 + 0.16, 0.0, 1.0);
    let rgb = vec3<f32>(select(paper, y, y > 1.0));
    return vec4<f32>(mix(c.rgb, rgb, params.strength), c.a);
}

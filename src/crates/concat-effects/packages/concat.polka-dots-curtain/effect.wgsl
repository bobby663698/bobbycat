// SPDX-License-Identifier: MIT
// Original GLSL by bobylito (GL Transitions, PolkaDotsCurtain).

fn transition(uv: vec2<f32>, progress: f32) -> vec4<f32> {
    if progress <= 0.0 { return from_at(uv); }
    if progress >= 1.0 { return to_at(uv); }
    let dot_distance = distance(fract(uv * 20.0), vec2<f32>(0.5));
    let radius = progress / max(length(uv), 1e-6);
    if dot_distance < radius { return to_at(uv); }
    return from_at(uv);
}

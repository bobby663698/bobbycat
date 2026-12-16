// SPDX-License-Identifier: AGPL-3.0-or-later
struct Params { softness: f32 }

fn transition(uv: vec2<f32>, progress: f32) -> vec4<f32> {
    if progress <= 0.0 { return from_at(uv); }
    if progress >= 1.0 { return to_at(uv); }
    let edge = (uv.x + abs(fract(uv.y * 8.0) - 0.5) * 0.4) / 1.2;
    let radius = max(0.001, params.softness * 0.08);
    let weight = smoothstep(-radius, radius, progress - edge);
    return mix(from_at(uv), to_at(uv), weight);
}

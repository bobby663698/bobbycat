// SPDX-License-Identifier: MIT
// Original GLSL by nwoeanhinnogaehr (GL Transitions, SimpleFlip).

fn transition(uv: vec2<f32>, progress: f32) -> vec4<f32> {
    let half_width = abs(progress - 0.5);
    let x = uv.x - 0.5;
    if half_width <= 1e-6 || abs(x) > half_width {
        return vec4<f32>(0.0);
    }
    let at = vec2<f32>(x * 0.5 / half_width + 0.5, uv.y);
    if progress < 0.5 { return from_at(at); }
    return to_at(at);
}

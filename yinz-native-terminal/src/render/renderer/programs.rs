use crate::render::gl::Gl;
use crate::render::graphics::ShaderDialect;
use crate::render::renderer::Pass;
use anyhow::Result;

pub(crate) const SOLID_VERTEX: &str = r#"uniform vec2 u_viewport;
uniform vec2 u_origin;
in vec2 a_position;
in vec3 a_color;
out vec3 v_color;
void main() {
    v_color = a_color;
    vec2 position = a_position + u_origin;
    vec2 ndc = vec2(position.x / u_viewport.x * 2.0 - 1.0,
                    1.0 - position.y / u_viewport.y * 2.0);
    gl_Position = vec4(ndc, 0.0, 1.0);
}
"#;

pub(crate) const SOLID_FRAGMENT: &str = r#"in vec3 v_color;
out vec4 o_color;
void main() {
    o_color = vec4(v_color, 1.0);
}
"#;

pub(crate) const TRAIL_VERTEX: &str = r#"uniform vec2 u_viewport;
uniform vec2 u_origin;
in vec2 a_position;
in vec4 a_color;
out vec4 v_color;
void main() {
    v_color = a_color;
    vec2 position = a_position + u_origin;
    vec2 ndc = vec2(position.x / u_viewport.x * 2.0 - 1.0,
                    1.0 - position.y / u_viewport.y * 2.0);
    gl_Position = vec4(ndc, 0.0, 1.0);
}
"#;

pub(crate) const TRAIL_FRAGMENT: &str = r#"in vec4 v_color;
out vec4 o_color;
void main() {
    o_color = vec4(v_color.rgb * v_color.a, v_color.a);
}
"#;

pub(crate) const GLYPH_VERTEX: &str = r#"uniform vec2 u_viewport;
uniform vec2 u_origin;
in vec2 a_position;
in vec2 a_texcoord;
in vec3 a_color;
out vec2 v_texcoord;
out vec3 v_color;
void main() {
    v_texcoord = a_texcoord;
    v_color = a_color;
    vec2 position = a_position + u_origin;
    vec2 ndc = vec2(position.x / u_viewport.x * 2.0 - 1.0,
                    1.0 - position.y / u_viewport.y * 2.0);
    gl_Position = vec4(ndc, 0.0, 1.0);
}
"#;

pub(crate) const GLYPH_FRAGMENT: &str = r#"uniform sampler2D u_atlas;
in vec2 v_texcoord;
in vec3 v_color;
out vec4 o_color;
void main() {
    float coverage = texture(u_atlas, v_texcoord).r;
    o_color = vec4(v_color * coverage, coverage);
}
"#;

pub(crate) const COLOR_FRAGMENT: &str = r#"uniform sampler2D u_atlas;
in vec2 v_texcoord;
in vec3 v_color;
out vec4 o_color;
void main() {
    vec4 texel = texture(u_atlas, v_texcoord);
    vec3 tinted = texel.rgb * v_color;
    o_color = vec4(tinted * texel.a, texel.a);
}
"#;

/// Copies premultiplied pixels unchanged.
pub(crate) const COPY_FRAGMENT: &str = r#"uniform sampler2D u_atlas;
in vec2 v_texcoord;
in vec3 v_color;
out vec4 o_color;
void main() {
    o_color = texture(u_atlas, v_texcoord);
}
"#;

pub(super) fn premultiplied_blending(gl: &Gl) {
    gl.blend_func_separate(
        glow::ONE,
        glow::ONE_MINUS_SRC_ALPHA,
        glow::ONE,
        glow::ONE_MINUS_SRC_ALPHA,
    );
}

fn pass(gl: &Gl, program: glow::Program, inputs: &[(&str, usize)]) -> Result<Pass> {
    Ok(Pass {
        viewport: gl.uniform(program, "u_viewport"),
        origin: gl.uniform(program, "u_origin"),
        program,
        vertices: gl.vertex_buffer(program, inputs)?,
    })
}

/// Vertices of [`super::SOLID_STRIDE`].
pub(super) fn solid_pass(gl: &Gl, program: glow::Program) -> Result<Pass> {
    pass(gl, program, &[("a_position", 2), ("a_color", 3)])
}

/// Vertices of [`super::TRAIL_STRIDE`].
pub(super) fn trail_pass(gl: &Gl, program: glow::Program) -> Result<Pass> {
    pass(gl, program, &[("a_position", 2), ("a_color", 4)])
}

/// Vertices of [`super::GLYPH_STRIDE`].
pub(super) fn textured_pass(gl: &Gl, program: glow::Program) -> Result<Pass> {
    pass(
        gl,
        program,
        &[("a_position", 2), ("a_texcoord", 2), ("a_color", 3)],
    )
}

pub(super) fn draw_pass(
    gl: &Gl,
    pass: &Pass,
    vertices: &[f32],
    stride: i32,
    viewport: (f32, f32),
    origin: (f32, f32),
) {
    if vertices.is_empty() {
        return;
    }
    let bound = pass.select(gl, viewport, origin);
    bound.write(vertices);
    bound.draw(0, vertices.len() as i32 / (stride / 4));
}

pub(super) fn link(
    gl: &Gl,
    dialect: ShaderDialect,
    vertex: &str,
    fragment: &str,
) -> Result<glow::Program> {
    gl.link(&dialect.source(vertex), &dialect.source(fragment))
}

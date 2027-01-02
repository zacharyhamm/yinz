pub mod atlas;
pub(crate) mod bar_rows;
pub mod cursor_trail;
#[expect(unsafe_code, reason = "glow leaves every OpenGL call unsafe")]
pub mod gl;
pub mod graphics;
pub mod image_io;
pub mod pacing;
pub mod renderer;
pub mod retained;
pub mod scene;
pub mod scroll_animation;
pub mod sprites;

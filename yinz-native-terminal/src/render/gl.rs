//! OpenGL behind safe calls.
//!
//! `glow` leaves every call unsafe, for two reasons: the context must be current, and some calls
//! read or write client memory of a size that only their arguments imply. [`Gl::new`] asks its
//! caller for the first. The second is checked here, before each upload, readback and draw. What
//! is left takes plain values and object names. GL checks those itself and reports a bad one
//! through [`Gl::error`].
//!
//! One case stays open. After an upload runs out of memory, GL does not define what a later draw
//! does. Asking for an error after each upload would cost a round trip to the driver.

use anyhow::{anyhow, ensure, Context, Result};
use glow::HasContext;
use std::{cell::Cell, marker::PhantomData, ops::Range};

/// Raw pointers are neither Send nor Sync, and a context is current on one thread.
type OneThread = PhantomData<*const ()>;

pub struct Gl {
    context: glow::Context,
    /// The vertex array that the next draw uses.
    bound: Cell<Option<glow::VertexArray>>,
    thread: OneThread,
}

/// What a texture stores and how its pixels arrive: one byte for each channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixelFormat {
    Red,
    Rgba,
}

impl PixelFormat {
    fn format(self) -> u32 {
        match self {
            Self::Red => glow::RED,
            Self::Rgba => glow::RGBA,
        }
    }

    fn internal_format(self) -> i32 {
        let format = match self {
            Self::Red => glow::R8,
            Self::Rgba => glow::RGBA8,
        };
        format as i32
    }

    /// The bytes of this many rows, without padding: [`Gl::new`] sets the alignment to one.
    fn bytes(self, width: u32, rows: u32) -> Result<usize> {
        let channels = match self {
            Self::Red => 1,
            Self::Rgba => 4,
        };
        (width as usize)
            .checked_mul(rows as usize)
            .and_then(|pixels| pixels.checked_mul(channels))
            .context("the image does not fit in memory")
    }
}

/// Vertices of floats in GPU memory, with the program inputs they feed.
pub struct VertexBuffer {
    array: glow::VertexArray,
    buffer: glow::Buffer,
    floats_per_vertex: usize,
    /// How many floats the GPU has storage for.
    stored: Cell<usize>,
    thread: OneThread,
}

/// A vertex buffer that the following calls use, until another one is bound.
pub struct BoundVertices<'a> {
    gl: &'a Gl,
    vertices: &'a VertexBuffer,
}

/// Forwards calls that take nothing but values and object names.
macro_rules! forward {
    ($($name:ident($($argument:ident: $kind:ty),*);)*) => {
        impl Gl {
            $(pub fn $name(&self, $($argument: $kind),*) {
                // SAFETY: the context is current by the contract of `Gl::new`. The call touches
                // no client memory, and GL turns invalid values and names into an error.
                unsafe { self.context.$name($($argument),*) }
            })*
        }
    };
}

forward! {
    active_texture(unit: u32);
    bind_framebuffer(target: u32, framebuffer: Option<glow::Framebuffer>);
    bind_texture(target: u32, texture: Option<glow::Texture>);
    blend_color(red: f32, green: f32, blue: f32, alpha: f32);
    blend_func_separate(src_rgb: u32, dst_rgb: u32, src_alpha: u32, dst_alpha: u32);
    clear(mask: u32);
    clear_color(red: f32, green: f32, blue: f32, alpha: f32);
    delete_framebuffer(framebuffer: glow::Framebuffer);
    delete_texture(texture: glow::Texture);
    disable(capability: u32);
    enable(capability: u32);
    framebuffer_texture_2d(
        target: u32,
        attachment: u32,
        texture_target: u32,
        texture: Option<glow::Texture>,
        level: i32
    );
    generate_mipmap(target: u32);
    scissor(x: i32, y: i32, width: i32, height: i32);
    tex_parameter_i32(target: u32, parameter: u32, value: i32);
    uniform_2_f32(location: Option<&glow::UniformLocation>, x: f32, y: f32);
    use_program(program: Option<glow::Program>);
    viewport(x: i32, y: i32, width: i32, height: i32);
}

impl Gl {
    /// Takes over a context.
    ///
    /// # Safety
    /// The context must be current on this thread for as long as the returned value, or a
    /// [`VertexBuffer`] made with it, is used. Nothing else may change its pixel store
    /// parameters, its buffer bindings or its vertex array binding.
    pub unsafe fn new(context: glow::Context) -> Self {
        // Rows of one-byte pixels are not padded.
        // SAFETY: the caller made the context current, and the call only takes values.
        unsafe { context.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1) };
        Self {
            context,
            bound: Cell::new(None),
            thread: PhantomData,
        }
    }

    pub fn version(&self) -> &glow::Version {
        self.context.version()
    }

    /// Takes the oldest error since the last call, or [`glow::NO_ERROR`].
    pub fn error(&self) -> u32 {
        // SAFETY: the context is current, and the call takes nothing.
        unsafe { self.context.get_error() }
    }

    pub fn max_texture_size(&self) -> i32 {
        // SAFETY: the context is current. This parameter is one integer, and glow passes storage
        // for one. Parameters with more values would overrun it, so callers cannot choose.
        unsafe { self.context.get_parameter_i32(glow::MAX_TEXTURE_SIZE) }
    }

    pub fn create_framebuffer(&self) -> Result<glow::Framebuffer> {
        // SAFETY: the context is current, and glow owns the storage for the name.
        unsafe { self.context.create_framebuffer() }.map_err(|e| anyhow!(e))
    }

    pub fn framebuffer_status(&self, target: u32) -> u32 {
        // SAFETY: the context is current, and the call only takes a value.
        unsafe { self.context.check_framebuffer_status(target) }
    }

    pub fn create_texture(&self) -> Result<glow::Texture> {
        // SAFETY: the context is current, and glow owns the storage for the name.
        unsafe { self.context.create_texture() }.map_err(|e| anyhow!(e))
    }

    /// Gives the bound 2D texture new storage, with these pixels or undefined ones.
    pub fn texture_image(
        &self,
        format: PixelFormat,
        (width, height): (u32, u32),
        pixels: Option<&[u8]>,
    ) -> Result<()> {
        if let Some(pixels) = pixels {
            check_pixels(pixels.len(), format.bytes(width, height)?)?;
        }
        let (columns, rows) = (dimension(width)?, dimension(height)?);
        // SAFETY: the context is current. GL reads `height` unpadded rows of `width` pixels,
        // which the check above found in the slice, or nothing if there is none.
        unsafe {
            self.context.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                format.internal_format(),
                columns,
                rows,
                0,
                format.format(),
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(pixels),
            );
        }
        Ok(())
    }

    /// Replaces these whole rows of the bound 2D texture, which is `width` pixels wide.
    pub fn texture_rows(
        &self,
        format: PixelFormat,
        width: u32,
        rows: Range<u32>,
        pixels: &[u8],
    ) -> Result<()> {
        let count = rows.end.saturating_sub(rows.start);
        check_pixels(pixels.len(), format.bytes(width, count)?)?;
        let (top, width, count) = (dimension(rows.start)?, dimension(width)?, dimension(count)?);
        // SAFETY: the context is current. GL reads `count` unpadded rows of `width` pixels,
        // which the check above found in the slice.
        unsafe {
            self.context.tex_sub_image_2d(
                glow::TEXTURE_2D,
                0,
                0,
                top,
                width,
                count,
                format.format(),
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(pixels)),
            );
        }
        Ok(())
    }

    /// Links a program from complete shader sources.
    pub fn link(&self, vertex: &str, fragment: &str) -> Result<glow::Program> {
        let gl = &self.context;
        // SAFETY: the context is current. glow passes each source with its length, and owns the
        // storage for names, states and logs. Every name below comes from a call here.
        unsafe {
            let program = gl.create_program().map_err(|e| anyhow!(e))?;
            let mut shaders = Vec::new();

            for (kind, source) in [
                (glow::VERTEX_SHADER, vertex),
                (glow::FRAGMENT_SHADER, fragment),
            ] {
                let shader = gl.create_shader(kind).map_err(|e| anyhow!(e))?;
                gl.shader_source(shader, source);
                gl.compile_shader(shader);
                if !gl.get_shader_compile_status(shader) {
                    return Err(anyhow!(
                        "shader compilation failed: {}",
                        gl.get_shader_info_log(shader)
                    ));
                }
                gl.attach_shader(program, shader);
                shaders.push(shader);
            }

            gl.link_program(program);
            if !gl.get_program_link_status(program) {
                return Err(anyhow!(
                    "program link failed: {}",
                    gl.get_program_info_log(program)
                ));
            }
            for shader in shaders {
                gl.detach_shader(program, shader);
                gl.delete_shader(shader);
            }

            Ok(program)
        }
    }

    pub fn uniform(&self, program: glow::Program, name: &str) -> Option<glow::UniformLocation> {
        // SAFETY: the context is current, and glow passes the name as a C string.
        unsafe { self.context.get_uniform_location(program, name) }
    }

    /// Makes an empty vertex buffer whose vertices consist of these inputs of `program`, each
    /// with its number of floats, one after another. Leaves it bound.
    pub fn vertex_buffer(
        &self,
        program: glow::Program,
        inputs: &[(&str, usize)],
    ) -> Result<VertexBuffer> {
        // SAFETY: the context is current, and glow owns the storage for the name.
        let array = unsafe { self.context.create_vertex_array() }.map_err(|e| anyhow!(e))?;
        // SAFETY: as above.
        let buffer = unsafe { self.context.create_buffer() }.map_err(|e| anyhow!(e))?;
        let vertices = VertexBuffer {
            array,
            buffer,
            floats_per_vertex: inputs.iter().map(|(_, floats)| floats).sum(),
            stored: Cell::new(0),
            thread: PhantomData,
        };
        ensure!(
            vertices.floats_per_vertex > 0 && inputs.iter().all(|(_, n)| (1..=4).contains(n)),
            "a vertex input has one to four floats"
        );
        self.bind_vertices(&vertices);
        let stride = (vertices.floats_per_vertex * size_of::<f32>()) as i32;
        let mut offset = 0;
        for &(name, floats) in inputs {
            // SAFETY: the context is current, and glow passes the name as a C string.
            let location = unsafe { self.context.get_attrib_location(program, name) };
            if let Some(location) = location {
                // SAFETY: the context is current. The vertex array and its buffer are bound, so
                // GL takes the offset as one into that buffer, not as a client address. Each
                // input lies inside the stride, so `BoundVertices::draw` can bound all reads by
                // counting whole vertices.
                unsafe {
                    self.context.enable_vertex_attrib_array(location);
                    self.context.vertex_attrib_pointer_f32(
                        location,
                        floats as i32,
                        glow::FLOAT,
                        false,
                        stride,
                        offset,
                    );
                }
            }
            offset += (floats * size_of::<f32>()) as i32;
        }
        Ok(vertices)
    }

    pub fn bind_vertices<'a>(&'a self, vertices: &'a VertexBuffer) -> BoundVertices<'a> {
        // SAFETY: the context is current, and the calls only take names.
        unsafe {
            self.context.bind_vertex_array(Some(vertices.array));
            self.context
                .bind_buffer(glow::ARRAY_BUFFER, Some(vertices.buffer));
        }
        self.bound.set(Some(vertices.array));
        BoundVertices { gl: self, vertices }
    }

    pub fn unbind_vertices(&self) {
        // SAFETY: the context is current, and the call only takes a name.
        unsafe { self.context.bind_vertex_array(None) };
        self.bound.set(None);
    }

    /// Reads the lower left corner of the framebuffer as RGBA, the bottom row first.
    #[cfg(test)]
    pub fn read_pixels(&self, (width, height): (u32, u32)) -> Vec<u8> {
        let mut pixels = vec![0; PixelFormat::Rgba.bytes(width, height).unwrap()];
        let (columns, rows) = (dimension(width).unwrap(), dimension(height).unwrap());
        // SAFETY: the context is current. Rows of four-byte pixels need no padding under any
        // pack alignment up to the default of four, so they fill exactly this vector.
        unsafe {
            self.context.read_pixels(
                0,
                0,
                columns,
                rows,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut pixels)),
            );
        }
        pixels
    }

    /// The context itself, for tests that provoke errors. Every call on it is unsafe.
    #[cfg(test)]
    pub fn raw(&self) -> &glow::Context {
        &self.context
    }
}

impl BoundVertices<'_> {
    /// Replaces the whole buffer.
    pub fn write(&self, vertices: &[f32]) {
        self.check_bound();
        // SAFETY: the context is current, and glow passes the slice with its length.
        unsafe {
            self.gl.context.buffer_data_u8_slice(
                glow::ARRAY_BUFFER,
                bytemuck::cast_slice(vertices),
                glow::DYNAMIC_DRAW,
            );
        }
        self.vertices.stored.set(vertices.len());
    }

    /// Replaces the floats from `offset` on.
    pub fn update(&self, offset: usize, vertices: &[f32]) {
        self.check_bound();
        let stored = self.vertices.stored.get();
        assert!(
            offset <= stored && vertices.len() <= stored - offset,
            "vertices beyond the buffer: {} at {offset} of {stored}",
            vertices.len()
        );
        // SAFETY: the context is current, and glow passes the slice with its length. The
        // destination lies inside the buffer.
        unsafe {
            self.gl.context.buffer_sub_data_u8_slice(
                glow::ARRAY_BUFFER,
                (offset * size_of::<f32>()) as i32,
                bytemuck::cast_slice(vertices),
            );
        }
    }

    /// Draws `count` vertices from `first` on as triangles.
    pub fn draw(&self, first: i32, count: i32) {
        self.check_bound();
        let stored = self.vertices.stored.get() / self.vertices.floats_per_vertex;
        let end = first.checked_add(count).map(usize::try_from);
        assert!(
            first >= 0 && count >= 0 && matches!(end, Some(Ok(end)) if end <= stored),
            "drew {count} vertices from {first} of {stored}"
        );
        // SAFETY: the context is current. The bound vertex array reads only from its buffer, one
        // stride for each vertex, and the buffer holds all of these vertices.
        unsafe { self.gl.context.draw_arrays(glow::TRIANGLES, first, count) };
    }

    fn check_bound(&self) {
        assert!(
            self.gl.bound.get() == Some(self.vertices.array),
            "another vertex buffer was bound"
        );
    }
}

fn dimension(pixels: u32) -> Result<i32> {
    i32::try_from(pixels).context("the image is too large for a texture")
}

fn check_pixels(available: usize, needed: usize) -> Result<()> {
    ensure!(
        available >= needed,
        "the image has {available} bytes of pixels, but its size needs {needed}"
    );
    Ok(())
}

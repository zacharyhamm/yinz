use std::io::{Read, Seek};
use std::path::Path;

mod uploads;
pub use uploads::KittyUploadBatch;

pub const MAX_DECODED_BYTES: usize = 104_857_600;
const MAX_ENCODED_BYTES: usize = MAX_DECODED_BYTES.div_ceil(3) * 4;
pub const MAX_DIMENSION: u32 = 10_000;

/// How deep a chain of relative placements may go before the terminal refuses with `ETOODEEP`.
///
/// Spec, "Relative placements": "the terminal is free to impose a limit on the depth of the chain,
/// but it must support a depth of at least 8". Resolving a chain is a walk per placement per
/// refresh, so the limit is what keeps that bounded.
pub const MAX_RELATIVE_DEPTH: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KittyAction {
    Transmit,
    TransmitAndDisplay,
    Display,
    Delete,
    Query,
    /// `a=f`: transmit one animation frame of an existing image.
    Frame,
    /// `a=a`: control playback of an image's animation.
    Animate,
    /// `a=c`: compose a rectangle of one frame onto another.
    Compose,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KittyFormat {
    Rgb24,
    Rgba32,
    Png,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KittyMedium {
    Direct,
    File,
    TempFile,
    SharedMemory,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KittyErrorCode {
    Einval,
    Enoent,
    Ebadf,
    Ebadpng,
    Enodata,
    Enospc,
    Enotsupported,
    /// Spec, "Relative placements": the parent image or placement a `P`/`Q` pair names does not
    /// exist.
    Enoparent,
    /// The parent chain a relative placement would join loops back to itself.
    Ecycle,
    /// The parent chain is longer than [`MAX_RELATIVE_DEPTH`].
    Etoodeep,
}

impl KittyErrorCode {
    pub fn as_str(&self) -> &'static str {
        match self {
            KittyErrorCode::Einval => "EINVAL",
            KittyErrorCode::Enoent => "ENOENT",
            KittyErrorCode::Ebadf => "EBADF",
            KittyErrorCode::Ebadpng => "EBADPNG",
            KittyErrorCode::Enodata => "ENODATA",
            KittyErrorCode::Enospc => "ENOSPC",
            KittyErrorCode::Enotsupported => "ENOTSUPPORTED",
            KittyErrorCode::Enoparent => "ENOPARENT",
            KittyErrorCode::Ecycle => "ECYCLE",
            KittyErrorCode::Etoodeep => "ETOODEEP",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct KittyError {
    pub code: KittyErrorCode,
    pub message: String,
    pub image_id: Option<u32>,
    pub image_number: Option<u32>,
    pub placement_id: Option<u32>,
    pub quiet: u8,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DecodedImage {
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub format: KittyFormat,
}

#[derive(Debug, Clone, PartialEq)]
pub struct KittyCommand {
    pub action: KittyAction,
    pub format: KittyFormat,
    pub medium: KittyMedium,
    pub image_id: Option<u32>,
    pub image_number: Option<u32>,
    pub placement_id: Option<u32>,
    pub pixel_width: Option<u32>,
    pub pixel_height: Option<u32>,
    pub compressed: bool,
    pub more_chunks: bool,
    pub data_size: Option<u32>,
    pub data_offset: Option<u32>,
    pub source_x: u32,
    pub source_y: u32,
    pub source_w: u32,
    pub source_h: u32,
    pub columns: u32,
    pub rows: u32,
    pub cell_offset_x: u32,
    pub cell_offset_y: u32,
    pub z_index: i32,
    pub quiet: u8,
    pub suppress_cursor_movement: bool,
    pub delete_specifier: Option<char>,
    /// The `U` key: this is a *virtual* placement, a prototype that unicode placeholder cells
    /// instantiate rather than something drawn at the cursor.
    pub virtual_placement: bool,
    /// The `P` key: the image id of the placement this one is positioned relative to. `P=0` is
    /// read as "absent" rather than as image zero, matching how `i=0` is read elsewhere.
    pub parent_image_id: Option<u32>,
    /// The `Q` key: which placement *of* [`Self::parent_image_id`] to hang off. Absent means any
    /// of them, which is what lets a client name a virtual parent it never gave a placement id.
    pub parent_placement_id: Option<u32>,
    /// The `H` and `V` keys: the offset from the parent's top-left corner in cells, right and down
    /// positive.
    pub relative_offset_cells: (i32, i32),
    pub image: Option<DecodedImage>,
}

impl KittyCommand {
    /// Exact payload needed for a raw, uncompressed image. Excess data is
    /// discarded by the decoder, so reading it from a file is unnecessary.
    fn raw_size(&self) -> Option<usize> {
        let bytes = match self.format {
            KittyFormat::Rgb24 => 3,
            KittyFormat::Rgba32 => 4,
            KittyFormat::Png => return None,
        };
        if self.compressed {
            return None;
        }
        (self.pixel_width? as usize)
            .checked_mul(self.pixel_height? as usize)?
            .checked_mul(bytes)
    }

    /// Whether this command asks for a placement positioned from another placement rather than
    /// from the cursor.
    pub fn is_relative(&self) -> bool {
        self.parent_image_id.is_some()
    }
}

/// The animation actions read the same key letters as the placement actions, with entirely
/// different meanings. Because `a=` may arrive *after* the keys it reinterprets, the keys are
/// parsed into the fields above regardless of action and given their animation meaning here, at
/// the point of use.
///
/// | key | field | `a=f` frame loading | `a=a` control | `a=c` composition |
/// |-----|-------|---------------------|---------------|-------------------|
/// | `c` | `columns` | base frame to copy | frame to make current | destination frame |
/// | `r` | `rows` | frame to edit | frame whose gap changes | source frame |
/// | `x` | `source_x` | left edge of the data | — | destination left edge |
/// | `y` | `source_y` | top edge of the data | — | destination top edge |
/// | `w` | `source_w` | — | — | rectangle width |
/// | `h` | `source_h` | — | — | rectangle height |
/// | `s` | `pixel_width` | data width (unchanged) | playback state | — |
/// | `v` | `pixel_height` | data height (unchanged) | loop count | — |
/// | `X` | `cell_offset_x` | composition mode | — | source left edge |
/// | `Y` | `cell_offset_y` | background colour | — | source top edge |
/// | `z` | `z_index` | gap in milliseconds | gap in milliseconds | — |
impl KittyCommand {
    /// `c`: the frame whose data is the base canvas for a new frame (`a=f`), or the frame to make
    /// current (`a=a`), or the destination of a composition (`a=c`). Zero means absent.
    pub fn base_frame(&self) -> Option<u32> {
        Some(self.columns).filter(|frame| *frame != 0)
    }
    /// `r`: the frame being edited (`a=f`, `a=a`) or read from (`a=c`). Zero means absent, which
    /// for `a=f` is the request to make a new frame.
    pub fn frame_target(&self) -> Option<u32> {
        Some(self.rows).filter(|frame| *frame != 0)
    }
    /// `z`: the gap in milliseconds before the next frame. Negative marks a gapless frame, one
    /// that is never displayed and exists only as base data for later frames.
    pub fn frame_gap_ms(&self) -> i32 {
        self.z_index
    }
    /// `s` under `a=a`: 1 stops the animation, 2 runs it while waiting for more frames, 3 runs it
    /// normally.
    pub fn animation_state(&self) -> Option<u32> {
        self.pixel_width.filter(|state| *state != 0)
    }
    /// `v` under `a=a`: how many times to loop. 0 is ignored, 1 is infinite.
    pub fn animation_loop_count(&self) -> Option<u32> {
        self.pixel_height.filter(|count| *count != 0)
    }
    /// Replacement is X=1 for frame data, C=1 for composition. With a=c,
    /// X is the source offset and C has no cursor movement to suppress.
    pub fn frame_overwrites(&self) -> bool {
        match self.action {
            KittyAction::Compose => self.suppress_cursor_movement,
            _ => self.cell_offset_x == 1,
        }
    }
    /// `Y` under `a=f`: the 32-bit RGBA colour the parts of a new frame the data does not cover are
    /// filled with. The default, 0, is a transparent black pixel.
    pub fn frame_background(&self) -> u32 {
        self.cell_offset_y
    }
}

impl Default for KittyCommand {
    fn default() -> Self {
        KittyCommand {
            action: KittyAction::Transmit,
            format: KittyFormat::Rgba32,
            medium: KittyMedium::Direct,
            image_id: None,
            image_number: None,
            placement_id: None,
            pixel_width: None,
            pixel_height: None,
            compressed: false,
            more_chunks: false,
            data_size: None,
            data_offset: None,
            source_x: 0,
            source_y: 0,
            source_w: 0,
            source_h: 0,
            columns: 0,
            rows: 0,
            cell_offset_x: 0,
            cell_offset_y: 0,
            z_index: 0,
            quiet: 0,
            suppress_cursor_movement: false,
            delete_specifier: None,
            virtual_placement: false,
            parent_image_id: None,
            parent_placement_id: None,
            relative_offset_cells: (0, 0),
            image: None,
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct EchoFields {
    image_id: Option<u32>,
    image_number: Option<u32>,
    placement_id: Option<u32>,
    quiet: u8,
}

impl EchoFields {
    fn from_command(command: &KittyCommand) -> Self {
        EchoFields {
            image_id: command.image_id,
            image_number: command.image_number,
            placement_id: command.placement_id,
            quiet: command.quiet,
        }
    }
    fn error(&self, code: KittyErrorCode, message: &str) -> KittyError {
        KittyError {
            code,
            message: message.to_owned(),
            image_id: self.image_id,
            image_number: self.image_number,
            placement_id: self.placement_id,
            quiet: self.quiet,
        }
    }
}

#[derive(Debug, Clone)]
pub struct KittyCommandParser {
    pending: Option<PendingUpload>,
    /// Whether to leave the temporary files and shared memory objects that commands name.
    keeps_files: bool,
}

#[derive(Debug, Clone)]
struct PendingUpload {
    command: KittyCommand,
    payload: ChunkedPayload,
}

/// Decode complete quartets as they arrive. A large direct upload otherwise holds
/// both the encoded and decoded image and stalls the screen on the last APC.
#[derive(Debug, Clone, Default)]
struct ChunkedPayload {
    encoded_len: usize,
    bytes: Vec<u8>,
    tail: Vec<u8>,
    padded: bool,
    invalid: bool,
}

fn unpadded(payload: &[u8]) -> &[u8] {
    let end = payload
        .iter()
        .rposition(|b| *b != b'=')
        .map_or(0, |i| i + 1);
    &payload[..end]
}

impl ChunkedPayload {
    fn append(&mut self, payload: &[u8]) {
        self.encoded_len += payload.len();
        let mut data = unpadded(payload);
        // Padding can straddle chunks, but nothing except padding may follow it.
        // Report errors only with the final command, including any later q setting.
        self.invalid |= self.padded && !data.is_empty();
        self.padded |= data.len() != payload.len();
        if self.invalid {
            return;
        }
        let decoder = base64_simd::STANDARD_NO_PAD;
        // decode_append itself reserves exactly one chunk. Grow geometrically instead.
        self.bytes.reserve((data.len() + self.tail.len()) / 4 * 3);
        if !self.tail.is_empty() {
            let take = data.len().min(4 - self.tail.len());
            self.tail.extend_from_slice(&data[..take]);
            if self.tail.len() < 4 {
                return;
            }
            self.invalid |= decoder.decode_append(&self.tail, &mut self.bytes).is_err();
            self.tail.clear();
            data = &data[take..];
        }
        let (body, tail) = data.split_at(data.len() / 4 * 4);
        self.invalid |= decoder.decode_append(body, &mut self.bytes).is_err();
        self.tail.extend_from_slice(tail);
    }

    fn finish(mut self) -> Option<Vec<u8>> {
        if self.invalid {
            return None;
        }
        base64_simd::STANDARD_NO_PAD
            .decode_append(&self.tail, &mut self.bytes)
            .ok()?;
        Some(self.bytes)
    }
}

impl KittyCommandParser {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        KittyCommandParser {
            pending: None,
            keeps_files: false,
        }
    }
    /// A copy for commands that this parser is yet to be given as well. It reads the files they
    /// name without removing them, so that this parser still finds them.
    pub fn read_ahead(&self) -> Self {
        KittyCommandParser {
            pending: self.pending.clone(),
            keeps_files: true,
        }
    }
    pub fn parse(&mut self, raw: &[u8]) -> Option<Result<KittyCommand, KittyError>> {
        self.parse_in_read(raw, &[], &mut KittyUploadBatch::default())
    }
    /// The caller visits each complete APC in order. Only use `following` while
    /// VTE is in ground state and start a fresh batch for each read.
    pub fn parse_in_read<'a>(
        &mut self,
        raw: &[u8],
        following: &'a [u8],
        uploads: &mut KittyUploadBatch<'a>,
    ) -> Option<Result<KittyCommand, KittyError>> {
        if let Some(parsed) = uploads.next(raw) {
            return Some(parsed);
        }
        let (control, payload) = split_control_payload(raw);
        if self.pending.is_some() {
            let mut delete = false;
            let mut malformed = false;
            let mut invalid_more = false;
            let mut more_chunks = false;
            let mut quiet = None;
            // Continuations need only m and q. A delete cancels the pending
            // upload and is then parsed as a fresh command, with its own echo.
            for field in control_fields(control) {
                match field {
                    Ok((b"a", b"d")) => delete = true,
                    Ok((b"m", value)) => match parse_u32(value) {
                        Some(0) => more_chunks = false,
                        Some(1) => more_chunks = true,
                        _ => invalid_more = true,
                    },
                    Ok((b"q", value)) => {
                        if let Some(q @ 0..=2) = parse_u32(value) {
                            quiet = Some(q as u8);
                        }
                    },
                    Err(()) => malformed = true,
                    _ => {},
                }
            }
            if malformed || (invalid_more && !delete) {
                let pending = self.pending.take().unwrap();
                let echo = EchoFields::from_command(&pending.command);
                return Some(Err(
                    echo.error(KittyErrorCode::Einval, "malformed control data")
                ));
            }
            if delete {
                self.pending = None;
            } else {
                let pending = self.pending.as_mut().unwrap();
                if let Some(q) = quiet {
                    pending.command.quiet = q;
                }
                if payload.len() > MAX_ENCODED_BYTES.saturating_sub(pending.payload.encoded_len) {
                    let error = EchoFields::from_command(&pending.command)
                        .error(KittyErrorCode::Einval, "image too large");
                    self.pending = None;
                    return Some(Err(error));
                }
                pending.payload.append(payload);
                if more_chunks {
                    return None;
                }
                let mut pending = self.pending.take().unwrap();
                pending.command.more_chunks = false;
                return Some(run_payload_pipeline(
                    pending.command,
                    pending.payload.finish(),
                    self.keeps_files,
                ));
            }
        }
        let command = match parse_control_data(control) {
            Ok(command) => command,
            Err(err) => return Some(Err(err)),
        };
        match command.action {
            KittyAction::Delete
            | KittyAction::Display
            | KittyAction::Animate
            | KittyAction::Compose => Some(Ok(command)),
            // Spec: frame data "is transmitted in exactly the same way as image data", so `a=f`
            // goes through chunking and the payload pipeline unchanged - `f`, `s`, `v`, `o`, `t`,
            // `S` and `O` all mean for a frame what they mean for an image.
            KittyAction::Frame
            | KittyAction::Transmit
            | KittyAction::TransmitAndDisplay
            | KittyAction::Query => {
                if payload.len() > MAX_ENCODED_BYTES {
                    return Some(Err(EchoFields::from_command(&command)
                        .error(KittyErrorCode::Einval, "image too large")));
                }
                if command.more_chunks {
                    let mut first = ChunkedPayload::default();
                    first.append(payload);
                    self.pending = Some(PendingUpload {
                        command,
                        payload: first,
                    });
                    None
                } else {
                    let decoded = decode_base64(unpadded(payload)).ok();
                    if !following.is_empty()
                        && !self.keeps_files
                        && let Some(parsed) = uploads.read(&command, decoded.as_deref(), following)
                    {
                        return Some(parsed);
                    }
                    Some(run_payload_pipeline(command, decoded, self.keeps_files))
                }
            },
        }
    }
    pub fn abort_pending(&mut self) {
        self.pending = None;
    }
    pub fn has_pending(&self) -> bool {
        self.pending.is_some()
    }
}

fn split_control_payload(raw: &[u8]) -> (&[u8], &[u8]) {
    match raw.iter().position(|b| *b == b';') {
        Some(pos) => (&raw[..pos], &raw[pos + 1..]),
        None => (raw, &raw[raw.len()..]),
    }
}

/// The `key=value` pairs of a kitty graphics control string, borrowed from it.
fn control_fields(control: &[u8]) -> impl Iterator<Item = Result<(&[u8], &[u8]), ()>> {
    control
        .split(|&b| b == b',')
        .filter(|segment| !segment.is_empty())
        .map(|segment| {
            let eq = segment
                .iter()
                .position(|&b| b == b'=')
                .filter(|&i| i != 0)
                .ok_or(())?;
            Ok((&segment[..eq], &segment[eq + 1..]))
        })
}

fn parse_u32(value: &[u8]) -> Option<u32> {
    std::str::from_utf8(value).ok()?.parse::<u32>().ok()
}

fn parse_i32(value: &[u8]) -> Option<i32> {
    std::str::from_utf8(value).ok()?.parse::<i32>().ok()
}

fn scan_echo_fields(control: &[u8]) -> EchoFields {
    let mut echo = EchoFields::default();
    for segment in control.split(|b| *b == b',') {
        if let Some(eq_pos) = segment.iter().position(|b| *b == b'=') {
            let key = &segment[..eq_pos];
            let value = &segment[eq_pos + 1..];
            match key {
                b"q" => {
                    if let Some(q @ 0..=2) = parse_u32(value) {
                        echo.quiet = q as u8;
                    }
                },
                b"i" => echo.image_id = parse_u32(value).or(echo.image_id),
                b"I" => echo.image_number = parse_u32(value).or(echo.image_number),
                b"p" => echo.placement_id = parse_u32(value).or(echo.placement_id),
                _ => {},
            }
        }
    }
    echo
}

pub fn parse_control_data(control: &[u8]) -> Result<KittyCommand, KittyError> {
    let echo = scan_echo_fields(control);
    let pairs = control_fields(control)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| echo.error(KittyErrorCode::Einval, "malformed control data"))?;
    let mut command = KittyCommand::default();
    for (key, value) in pairs {
        match key {
            b"a" => {
                if value.len() != 1 {
                    return Err(echo.error(KittyErrorCode::Einval, "invalid action"));
                }
                command.action = match value[0] {
                    b't' => KittyAction::Transmit,
                    b'T' => KittyAction::TransmitAndDisplay,
                    b'p' => KittyAction::Display,
                    b'd' => KittyAction::Delete,
                    b'q' => KittyAction::Query,
                    b'f' => KittyAction::Frame,
                    b'a' => KittyAction::Animate,
                    b'c' => KittyAction::Compose,
                    _ => return Err(echo.error(KittyErrorCode::Einval, "invalid action")),
                };
            },
            b"f" => {
                command.format = match parse_u32(value) {
                    Some(24) => KittyFormat::Rgb24,
                    Some(32) => KittyFormat::Rgba32,
                    Some(100) => KittyFormat::Png,
                    _ => return Err(echo.error(KittyErrorCode::Einval, "invalid format")),
                };
            },
            b"t" => {
                if value.len() != 1 {
                    return Err(echo.error(KittyErrorCode::Einval, "invalid transmission medium"));
                }
                command.medium = match value[0] {
                    b'd' => KittyMedium::Direct,
                    b'f' => KittyMedium::File,
                    b't' => KittyMedium::TempFile,
                    b's' => KittyMedium::SharedMemory,
                    _ => {
                        return Err(
                            echo.error(KittyErrorCode::Einval, "invalid transmission medium")
                        );
                    },
                };
            },
            b"s" => {
                command.pixel_width = Some(parse_u32(value).ok_or_else(|| {
                    echo.error(KittyErrorCode::Einval, "invalid value for key 's'")
                })?);
            },
            b"v" => {
                command.pixel_height = Some(parse_u32(value).ok_or_else(|| {
                    echo.error(KittyErrorCode::Einval, "invalid value for key 'v'")
                })?);
            },
            b"o" => {
                if value != b"z" {
                    return Err(echo.error(KittyErrorCode::Einval, "invalid compression"));
                }
                command.compressed = true;
            },
            b"m" => {
                command.more_chunks = match parse_u32(value) {
                    Some(0) => false,
                    Some(1) => true,
                    _ => {
                        return Err(echo.error(KittyErrorCode::Einval, "invalid value for key 'm'"));
                    },
                };
            },
            b"S" => {
                command.data_size = Some(parse_u32(value).ok_or_else(|| {
                    echo.error(KittyErrorCode::Einval, "invalid value for key 'S'")
                })?);
            },
            b"O" => {
                command.data_offset = Some(parse_u32(value).ok_or_else(|| {
                    echo.error(KittyErrorCode::Einval, "invalid value for key 'O'")
                })?);
            },
            b"i" => {
                command.image_id = Some(parse_u32(value).ok_or_else(|| {
                    echo.error(KittyErrorCode::Einval, "invalid value for key 'i'")
                })?);
            },
            b"I" => {
                command.image_number = Some(parse_u32(value).ok_or_else(|| {
                    echo.error(KittyErrorCode::Einval, "invalid value for key 'I'")
                })?);
            },
            b"p" => {
                command.placement_id = Some(parse_u32(value).ok_or_else(|| {
                    echo.error(KittyErrorCode::Einval, "invalid value for key 'p'")
                })?);
            },
            b"x" => {
                command.source_x = parse_u32(value).ok_or_else(|| {
                    echo.error(KittyErrorCode::Einval, "invalid value for key 'x'")
                })?;
            },
            b"y" => {
                command.source_y = parse_u32(value).ok_or_else(|| {
                    echo.error(KittyErrorCode::Einval, "invalid value for key 'y'")
                })?;
            },
            b"w" => {
                command.source_w = parse_u32(value).ok_or_else(|| {
                    echo.error(KittyErrorCode::Einval, "invalid value for key 'w'")
                })?;
            },
            b"h" => {
                command.source_h = parse_u32(value).ok_or_else(|| {
                    echo.error(KittyErrorCode::Einval, "invalid value for key 'h'")
                })?;
            },
            b"c" => {
                command.columns = parse_u32(value).ok_or_else(|| {
                    echo.error(KittyErrorCode::Einval, "invalid value for key 'c'")
                })?;
            },
            b"r" => {
                command.rows = parse_u32(value).ok_or_else(|| {
                    echo.error(KittyErrorCode::Einval, "invalid value for key 'r'")
                })?;
            },
            b"X" => {
                command.cell_offset_x = parse_u32(value).ok_or_else(|| {
                    echo.error(KittyErrorCode::Einval, "invalid value for key 'X'")
                })?;
            },
            b"Y" => {
                command.cell_offset_y = parse_u32(value).ok_or_else(|| {
                    echo.error(KittyErrorCode::Einval, "invalid value for key 'Y'")
                })?;
            },
            b"z" => {
                command.z_index = parse_i32(value).ok_or_else(|| {
                    echo.error(KittyErrorCode::Einval, "invalid value for key 'z'")
                })?;
            },
            b"q" => {
                command.quiet = match parse_u32(value) {
                    Some(q @ 0..=2) => q as u8,
                    _ => {
                        return Err(echo.error(KittyErrorCode::Einval, "invalid value for key 'q'"));
                    },
                };
            },
            b"C" => {
                command.suppress_cursor_movement = match parse_u32(value) {
                    Some(0) => false,
                    Some(1) => true,
                    _ => {
                        return Err(echo.error(KittyErrorCode::Einval, "invalid value for key 'C'"));
                    },
                };
            },
            b"d" => {
                if value.len() != 1 || !b"aAiInNcCpPqQxXyYzZrRfF".contains(&value[0]) {
                    return Err(echo.error(KittyErrorCode::Einval, "invalid delete specifier"));
                }
                command.delete_specifier = Some(value[0] as char);
            },
            b"U" => match parse_u32(value) {
                Some(virtual_placement) => command.virtual_placement = virtual_placement != 0,
                None => {
                    return Err(echo.error(KittyErrorCode::Einval, "invalid value for key 'U'"));
                },
            },
            // Spec, "Relative placements". `P=0` means "no parent" the way `i=0` means "no image
            // id": zero is the key's documented default, so spelling it out cannot be a request to
            // hang off image zero.
            b"P" => {
                command.parent_image_id = match parse_u32(value) {
                    Some(0) => None,
                    Some(parent_image_id) => Some(parent_image_id),
                    None => {
                        return Err(echo.error(KittyErrorCode::Einval, "invalid value for key 'P'"));
                    },
                };
            },
            b"Q" => {
                command.parent_placement_id = match parse_u32(value) {
                    Some(0) => None,
                    Some(parent_placement_id) => Some(parent_placement_id),
                    None => {
                        return Err(echo.error(KittyErrorCode::Einval, "invalid value for key 'Q'"));
                    },
                };
            },
            b"H" => {
                command.relative_offset_cells.0 = parse_i32(value).ok_or_else(|| {
                    echo.error(KittyErrorCode::Einval, "invalid value for key 'H'")
                })?;
            },
            b"V" => {
                command.relative_offset_cells.1 = parse_i32(value).ok_or_else(|| {
                    echo.error(KittyErrorCode::Einval, "invalid value for key 'V'")
                })?;
            },
            b"N" => {},
            _ => {},
        }
    }
    if command.image_id.unwrap_or(0) != 0 && command.image_number.is_some() {
        return Err(echo.error(
            KittyErrorCode::Einval,
            "must not specify both image id and image number",
        ));
    }
    Ok(command)
}

/// Spec, "the transmission medium": a `t=t` transfer may delete the file only when it is in a
/// known temporary directory **and** its path contains `tty-graphics-protocol`. The marker is what
/// distinguishes a file the client created for this transfer from any other file it happened to
/// name, so both conditions have to hold before deleting somebody's data.
fn should_delete_temp_file(path: &Path) -> bool {
    // Resolve `..` and directory symlinks, but keep the final entry: remove_file unlinks
    // that entry, whereas reading the image follows a final symlink to its target.
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return false;
    };
    let Ok(parent) = parent.join(".").canonicalize() else {
        return false;
    };
    let path = parent.join(name);
    let in_a_temporary_directory = [std::env::temp_dir(), "/tmp".into(), "/dev/shm".into()]
        .iter()
        .filter_map(|directory| directory.canonicalize().ok())
        .any(|directory| path.starts_with(directory));
    in_a_temporary_directory && path.to_string_lossy().contains("tty-graphics-protocol")
}

/// Read the `O`/`S` window of an already-open file, shared by every medium that names one.
fn read_range(
    mut file: std::fs::File,
    len: u64,
    command: &KittyCommand,
    echo: &EchoFields,
    unreadable: &str,
) -> Result<Vec<u8>, KittyError> {
    let start = command.data_offset.unwrap_or(0) as u64;
    if start > len {
        return Err(echo.error(KittyErrorCode::Ebadf, unreadable));
    }
    let available = len - start;
    let length = match command.data_size {
        Some(size) if size > 0 => std::cmp::min(size as u64, available),
        _ => available,
    };
    if length > MAX_DECODED_BYTES as u64 {
        return Err(echo.error(KittyErrorCode::Einval, "image too large"));
    }
    let length = length.min(command.raw_size().unwrap_or(MAX_DECODED_BYTES) as u64);
    let mut read = || -> std::io::Result<Vec<u8>> {
        #[cfg(unix)]
        {
            use crate::parallel;
            use std::os::unix::fs::FileExt;

            // Large file and POSIX shared memory uploads fault in many pages. Copy
            // disjoint ranges of the same open file without sharing its seek position.
            let len = length as usize;
            let workers = parallel::workers(len, 8 * 1024 * 1024);
            if workers > 1 {
                let mut bytes = vec![0; len];
                let part = len.div_ceil(workers);
                let mut results: Vec<_> = (0..workers).map(|_| Ok(())).collect();
                let jobs = bytes.chunks_mut(part).zip(&mut results).enumerate();
                parallel::for_each(jobs, workers, |(i, (dst, result))| {
                    *result = file.read_exact_at(dst, start + (i * part) as u64);
                });
                results.into_iter().collect::<std::io::Result<()>>()?;
                return Ok(bytes);
            }
        }
        if start > 0 {
            file.seek(std::io::SeekFrom::Start(start))?;
        }
        let mut bytes = Vec::with_capacity(length as usize);
        Read::by_ref(&mut file)
            .take(length)
            .read_to_end(&mut bytes)?;
        Ok(bytes)
    };
    read().map_err(|_| echo.error(KittyErrorCode::Ebadf, unreadable))
}

/// Read a `t=s` POSIX shared memory object and unlink it, as the spec requires: "The terminal
/// emulator must read the data from the memory object and then unlink and close it on POSIX."
/// The unlink happens whatever the read did, so a client that sent an unreadable object does not
/// leak it until reboot. With `keep`, somebody else is yet to read and unlink it.
///
/// On Linux an object is a file in a directory where every local user can create entries. The C
/// library refuses a symlink there, which rustix would follow. A FIFO must not block this thread,
/// which serves the whole session, and only a regular file is an object.
#[cfg(unix)]
fn read_shared_memory_object(
    name: &str,
    command: &KittyCommand,
    echo: &EchoFields,
    keep: bool,
) -> Result<Vec<u8>, KittyError> {
    use nix::{
        fcntl::OFlag,
        sys::{
            mman::{shm_open, shm_unlink},
            stat::Mode,
        },
    };

    const UNREADABLE: &str = "could not read shared memory object";
    const LINUX: bool = cfg!(target_os = "linux");
    let mut flags = OFlag::O_RDONLY;
    flags.set(OFlag::O_NONBLOCK, LINUX);
    let Ok(object) = shm_open(name, flags, Mode::empty()) else {
        return Err(echo.error(KittyErrorCode::Ebadf, UNREADABLE));
    };
    let file = std::fs::File::from(object);
    let read_result = match file.metadata() {
        Ok(metadata) if metadata.is_file() || !LINUX => {
            read_range(file, metadata.len(), command, echo, UNREADABLE)
        },
        _ => Err(echo.error(KittyErrorCode::Ebadf, UNREADABLE)),
    };
    if !keep {
        // Unlinking a name that is already gone is harmless.
        let _ = shm_unlink(name);
    }
    read_result
}

#[cfg(not(unix))]
fn read_shared_memory_object(
    _name: &str,
    _command: &KittyCommand,
    echo: &EchoFields,
    _keep: bool,
) -> Result<Vec<u8>, KittyError> {
    Err(echo.error(
        KittyErrorCode::Enotsupported,
        "shared memory transfer is not supported",
    ))
}

/// Decodes base64 whose padding has already been trimmed. Like the `base64` crate's strict
/// decoding, it rejects whitespace, stray padding and non-zero trailing bits.
pub(crate) fn decode_base64(unpadded: &[u8]) -> Result<Vec<u8>, base64_simd::Error> {
    base64_simd::STANDARD_NO_PAD.decode_to_vec(unpadded)
}

fn run_payload_pipeline(
    mut command: KittyCommand,
    decoded: Option<Vec<u8>>,
    keeps_files: bool,
) -> Result<KittyCommand, KittyError> {
    let echo = EchoFields::from_command(&command);
    let decoded =
        decoded.ok_or_else(|| echo.error(KittyErrorCode::Einval, "invalid base64 payload"))?;
    let data = match command.medium {
        KittyMedium::Direct => decoded,
        KittyMedium::SharedMemory => {
            let name = String::from_utf8(decoded).map_err(|_| {
                echo.error(KittyErrorCode::Ebadf, "invalid shared memory object name")
            })?;
            read_shared_memory_object(&name, &command, &echo, keeps_files)?
        },
        KittyMedium::File | KittyMedium::TempFile => {
            let path_string = String::from_utf8(decoded)
                .map_err(|_| echo.error(KittyErrorCode::Ebadf, "invalid file path"))?;
            let path = std::path::PathBuf::from(path_string);
            let metadata = std::fs::metadata(&path)
                .map_err(|_| echo.error(KittyErrorCode::Ebadf, "could not read file"))?;
            if !metadata.is_file() {
                return Err(echo.error(KittyErrorCode::Ebadf, "could not read file"));
            }
            let read_result = std::fs::File::open(&path)
                .map_err(|_| echo.error(KittyErrorCode::Ebadf, "could not read file"))
                .and_then(|file| {
                    read_range(file, metadata.len(), &command, &echo, "could not read file")
                });
            if command.medium == KittyMedium::TempFile
                && !keeps_files
                && should_delete_temp_file(&path)
            {
                let _ = std::fs::remove_file(&path);
            }
            read_result?
        },
    };
    let data = if command.compressed {
        let mut inflated = Vec::new();
        flate2::read::ZlibDecoder::new(&data[..])
            .take((MAX_DECODED_BYTES + 1) as u64)
            .read_to_end(&mut inflated)
            .map_err(|_| echo.error(KittyErrorCode::Einval, "could not inflate payload"))?;
        if inflated.len() > MAX_DECODED_BYTES {
            return Err(echo.error(KittyErrorCode::Einval, "image too large"));
        }
        inflated
    } else {
        data
    };
    let image = match command.format {
        KittyFormat::Rgb24 | KittyFormat::Rgba32 => {
            let bpp: u64 = if command.format == KittyFormat::Rgb24 {
                3
            } else {
                4
            };
            let width = command.pixel_width.unwrap_or(0);
            let height = command.pixel_height.unwrap_or(0);
            if width == 0 || height == 0 {
                return Err(echo.error(
                    KittyErrorCode::Einval,
                    "dimensions missing for raw image data",
                ));
            }
            if width > MAX_DIMENSION || height > MAX_DIMENSION {
                return Err(echo.error(KittyErrorCode::Einval, "image dimensions too large"));
            }
            let expected = width as u64 * height as u64 * bpp;
            if expected > MAX_DECODED_BYTES as u64 {
                return Err(echo.error(KittyErrorCode::Einval, "image too large"));
            }
            if (data.len() as u64) < expected {
                return Err(echo.error(
                    KittyErrorCode::Enodata,
                    "insufficient image data for dimensions",
                ));
            }
            let mut data = data;
            data.truncate(expected as usize);
            DecodedImage {
                bytes: data,
                width,
                height,
                format: command.format,
            }
        },
        KittyFormat::Png => decode_png(&data, &echo)?,
    };
    command.image = Some(image);
    Ok(command)
}

/// Expand independent runs into the final allocation. On large images even the
/// initial writes to an RGBA canvas can take a sizeable part of one refresh.
fn expand_rgba<const N: usize>(
    samples: &[u8],
    pixel: impl Fn([u8; N]) -> [u8; 4] + Sync,
) -> Vec<u8> {
    use crate::parallel;
    let samples = samples.as_chunks::<N>().0;
    let workers = parallel::workers(samples.len(), 1024 * 1024);
    if workers == 1 {
        return samples
            .iter()
            .copied()
            .map(pixel)
            .collect::<Vec<_>>()
            .into_flattened();
    }
    let mut rgba = vec![[0; 4]; samples.len()];
    let size = samples.len().div_ceil(workers);
    parallel::for_each(
        samples.chunks(size).zip(rgba.chunks_mut(size)),
        workers,
        |(src, dst)| {
            for (&sample, out) in src.iter().zip(dst) {
                *out = pixel(sample);
            }
        },
    );
    rgba.into_flattened()
}

pub(super) fn expand_rgb(bytes: &[u8]) -> Vec<u8> {
    expand_rgba(bytes, |[r, g, b]| [r, g, b, 255])
}

fn decode_png(data: &[u8], echo: &EchoFields) -> Result<DecodedImage, KittyError> {
    let limits = png::Limits {
        bytes: MAX_DECODED_BYTES,
    };
    let mut decoder = png::Decoder::new_with_limits(std::io::Cursor::new(data), limits);
    let header = decoder
        .read_header_info()
        .map_err(|_| echo.error(KittyErrorCode::Ebadpng, "invalid png data"))?;
    // Leave unpacking, interlacing and transparency to the decoder. For a
    // byte per index we can expand the palette in parallel after inflation.
    if header.color_type != png::ColorType::Indexed || header.bit_depth != png::BitDepth::Eight {
        decoder.set_transformations(png::Transformations::normalize_to_color8());
    }
    let mut reader = decoder
        .read_info()
        .map_err(|_| echo.error(KittyErrorCode::Ebadpng, "invalid png data"))?;
    let width = reader.info().width;
    let height = reader.info().height;
    if width == 0 || height == 0 || width > MAX_DIMENSION || height > MAX_DIMENSION {
        return Err(echo.error(KittyErrorCode::Einval, "image dimensions too large"));
    }
    if width as u64 * height as u64 * 4 > MAX_DECODED_BYTES as u64 {
        return Err(echo.error(KittyErrorCode::Einval, "image too large"));
    }
    let mut buf = vec![0; reader.output_buffer_size()];
    let out = reader
        .next_frame(&mut buf)
        .map_err(|_| echo.error(KittyErrorCode::Ebadpng, "invalid png data"))?;
    buf.truncate(out.buffer_size());
    let rgba = match out.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::Rgb => expand_rgb(&buf),
        png::ColorType::Grayscale => expand_rgba(&buf, |[g]| [g, g, g, 255]),
        png::ColorType::GrayscaleAlpha => expand_rgba(&buf, |[g, a]| [g, g, g, a]),
        png::ColorType::Indexed => {
            let info = reader.info();
            let rgb = info
                .palette
                .as_deref()
                .ok_or_else(|| echo.error(KittyErrorCode::Ebadpng, "missing png palette"))?;
            let colors = rgb.as_chunks::<3>().0;
            // Match png's RGBA expansion. Missing entries are opaque black,
            // missing alphas default to 255 and an overlong tRNS is ignored.
            let alpha = info
                .trns
                .as_deref()
                .filter(|a| a.len() <= colors.len())
                .unwrap_or_default();
            let mut palette = [[0, 0, 0, 255]; 256];
            for (i, (&[r, g, b], entry)) in colors.iter().zip(&mut palette).enumerate() {
                *entry = [r, g, b, alpha.get(i).copied().unwrap_or(255)];
            }
            expand_rgba(&buf, |[index]| palette[usize::from(index)])
        },
    };
    if rgba.len() > MAX_DECODED_BYTES {
        return Err(echo.error(KittyErrorCode::Einval, "image too large"));
    }
    Ok(DecodedImage {
        bytes: rgba,
        width: out.width,
        height: out.height,
        format: KittyFormat::Rgba32,
    })
}

#[cfg(test)]
#[path = "./unit/parser_tests.rs"]
mod parser_tests;

#[cfg(test)]
#[path = "./unit/parser_spec_tests.rs"]
mod parser_spec_tests;

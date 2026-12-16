//! Inline image previews over the Kitty graphics protocol.
//!
//! Ghostty implements the Kitty graphics protocol, including Unicode
//! placeholders. A preview is a block of `U+10EEEE` cells whose foreground
//! colour encodes an image id and whose combining diacritics encode the cell's
//! row and column. The image itself is transmitted once as a PNG with a
//! virtual placement (`U=1`), so scrolling and partial clipping are ordinary
//! text operations: ratatui repaints placeholder cells and Ghostty moves or
//! hides the image with them.
//!
//! Terminals without the protocol (or with it disabled) get no escape
//! sequences at all; Markdown image syntax stays as its original text.

use std::collections::{HashMap, VecDeque};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use image::imageops::FilterType;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

/// The Kitty Unicode placeholder character.
pub const PLACEHOLDER: char = '\u{10EEEE}';
/// Widest preview in cells. The first 240 diacritics cover every ordinary
/// terminal width without exhausting the table.
pub const MAX_IMAGE_COLS: u16 = 240;
/// Default tallest inline preview in rows for Markdown images and `/image`.
pub const MAX_IMAGE_ROWS: u16 = 16;
/// Tallest image the enlarged viewer may load. Bounded by [DIACRITICS] (297)
/// and by the 240-column limit.
pub const MAX_PREVIEW_ROWS: u16 = 240;
/// A raw image file above this size is rejected before it is decoded.
const MAX_IMAGE_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// Retain this many previews before the oldest terminal image is deleted.
const MAX_CACHE_ENTRIES: usize = 32;
/// Kitty's maximum base64 chunk payload.
const KITTY_CHUNK_BYTES: usize = 4096;

/// The image transport selected for this terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageProtocol {
    /// Ghostty, Kitty and other terminals implementing the Kitty graphics
    /// protocol with Unicode placeholders.
    Kitty,
    /// No inline images. Markdown syntax stays literal and `/image` explains
    /// what it needs.
    None,
}

impl ImageProtocol {
    pub fn detect() -> Self {
        Self::from_env(|name| std::env::var(name).ok())
    }

    /// Pure environment probe, split out so tests do not mutate process env.
    ///
    /// `INTRON_IMAGE_PROTOCOL=kitty|none` overrides detection for scripts and
    /// for tunnels where `TERM_PROGRAM` is rewritten. Ghostty sets both
    /// `TERM_PROGRAM=ghostty` and `GHOSTTY_RESOURCES_DIR`; we also accept the
    /// other terminals known to implement the Kitty graphics protocol.
    pub fn from_env<F>(get: F) -> Self
    where
        F: Fn(&str) -> Option<String>,
    {
        if let Some(value) = get("INTRON_IMAGE_PROTOCOL") {
            match value.trim().to_ascii_lowercase().as_str() {
                "kitty" => return Self::Kitty,
                "none" | "off" | "0" | "" => return Self::None,
                _ => {}
            }
        }
        if get("TERM_PROGRAM").is_some_and(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "ghostty" | "kitty" | "wezterm"
            )
        }) {
            return Self::Kitty;
        }
        if get("TERM").is_some_and(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "xterm-ghostty" | "xterm-kitty"
            )
        }) {
            return Self::Kitty;
        }
        if get("GHOSTTY_RESOURCES_DIR").is_some_and(|value| !value.trim().is_empty())
            || get("GHOSTTY_BIN_DIR").is_some_and(|value| !value.trim().is_empty())
            || get("KITTY_WINDOW_ID").is_some_and(|value| !value.trim().is_empty())
        {
            return Self::Kitty;
        }
        Self::None
    }
}

/// A parsed Markdown image line: `![alt](target "title")`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkdownImage<'a> {
    pub alt: &'a str,
    pub target: &'a str,
}

/// Parse one standalone Markdown image line. Inline images stay prose; a line
/// that is only an image becomes a preview box.
pub fn parse_standalone_image(line: &str) -> Option<MarkdownImage<'_>> {
    let trimmed = line.trim();
    let rest = trimmed.strip_prefix("![")?;
    let close = rest.find("](")?;
    let alt = &rest[..close];
    let after = rest.get(close + 2..)?;
    let body = after.strip_suffix(')')?.trim();
    // Target inside `<...>` may contain spaces; otherwise the target is one
    // whitespace-delimited token followed by an optional quoted title.
    let (target, remainder) = if let Some(angle) = body.strip_prefix('<') {
        let end = angle.find('>')?;
        let target = &angle[..end];
        let remainder = angle.get(end + 1..)?.trim();
        (target, remainder)
    } else {
        let end = body.find(char::is_whitespace).unwrap_or(body.len());
        (&body[..end], body[end..].trim())
    };
    if target.is_empty() || !remainder.is_empty() && !is_title(remainder) {
        return None;
    }
    Some(MarkdownImage { alt, target })
}

fn is_title(rest: &str) -> bool {
    let bytes = rest.as_bytes();
    if bytes.len() < 2 {
        return false;
    }
    matches!(
        (bytes[0], bytes[bytes.len() - 1]),
        (b'"', b'"') | (b'\'', b'\'') | (b'(', b')')
    )
}

/// Resolve a Markdown image target to a local path, or `None` for a remote or
/// inline resource that cannot be previewed from disk.
pub fn resolve_image_target(target: &str, base_dir: &Path) -> Option<PathBuf> {
    let target = target.trim();
    if target.is_empty() {
        return None;
    }
    let lowercase = target.to_ascii_lowercase();
    if lowercase.starts_with("http://")
        || lowercase.starts_with("https://")
        || lowercase.starts_with("data:")
        || lowercase.starts_with("mailto:")
    {
        return None;
    }
    let raw = target
        .strip_prefix("file://")
        .map(percent_decode)
        .unwrap_or_else(|| percent_decode(target));
    let path = if let Some(rest) = raw.strip_prefix("~/") {
        std::env::var_os("HOME")
            .map(|home| PathBuf::from(home).join(rest))
            .unwrap_or_else(|| PathBuf::from(&raw))
    } else {
        PathBuf::from(&raw)
    };
    if path.is_absolute() {
        Some(path)
    } else {
        Some(base_dir.join(path))
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let (Some(high), Some(low)) =
                (hex_digit(bytes[index + 1]), hex_digit(bytes[index + 2]))
        {
            out.push((high << 4) | low);
            index += 3;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// A preview box ready for the transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageRender {
    pub id: u32,
    pub cols: u16,
    pub rows: u16,
    pub source_width: u32,
    pub source_height: u32,
}

impl ImageRender {
    /// The 24-bit image id encoded in the placeholder foreground colour.
    pub fn color(&self) -> Color {
        Color::Rgb(
            ((self.id >> 16) & 0xFF) as u8,
            ((self.id >> 8) & 0xFF) as u8,
            (self.id & 0xFF) as u8,
        )
    }

    /// One placeholder cell's symbol: base character, row diacritic and column
    /// diacritic. The row/column are zero-based within the image grid.
    pub fn cell_symbol(&self, row: u16, col: u16) -> Option<String> {
        let row_mark = DIACRITICS.get(usize::from(row))?;
        let col_mark = DIACRITICS.get(usize::from(col))?;
        Some(format!("{PLACEHOLDER}{row_mark}{col_mark}"))
    }

    /// The whole placeholder grid as transcript lines.
    pub fn placeholder_lines(&self) -> Vec<Line<'static>> {
        let style = Style::default().fg(self.color());
        (0..self.rows)
            .map(|row| {
                let cells = (0..self.cols)
                    .filter_map(|col| {
                        self.cell_symbol(row, col)
                            .map(|symbol| Span::styled(symbol, style))
                    })
                    .collect::<Vec<_>>();
                Line::from(cells)
            })
            .collect()
    }
}

/// What happened when a Markdown image target was offered to the previewer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageOutcome {
    /// A preview box is ready; its cells are already on their way to Ghostty.
    Rendered(ImageRender),
    /// The terminal does not support inline previews; leave the source text.
    Unsupported,
    /// The target was remote or inline; leave the source text as prose.
    Ignored,
    /// The target is local but could not be read or decoded.
    Failed(String),
}

/// Cache of transmitted previews plus the escape sequences waiting to be
/// written to the terminal. Owned by the app and borrowed by Markdown layout.
pub struct ImageGallery {
    protocol: ImageProtocol,
    cell_pixels: (u32, u32),
    next_id: u32,
    entries: HashMap<CacheKey, ImageRender>,
    order: VecDeque<CacheKey>,
    pending: Vec<Vec<u8>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CacheKey {
    path: PathBuf,
    len: u64,
    modified_nanos: Option<u128>,
    max_cols: u16,
    max_rows: u16,
}

impl Default for ImageGallery {
    fn default() -> Self {
        Self::new()
    }
}

impl ImageGallery {
    pub fn new() -> Self {
        let cell_pixels = terminal_cell_pixels();
        Self::with_protocol(ImageProtocol::detect(), cell_pixels)
    }

    pub fn with_protocol(protocol: ImageProtocol, cell_pixels: (u32, u32)) -> Self {
        Self {
            protocol,
            cell_pixels: (cell_pixels.0.max(1), cell_pixels.1.max(1)),
            next_id: 1,
            entries: HashMap::new(),
            order: VecDeque::new(),
            pending: Vec::new(),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.protocol == ImageProtocol::Kitty
    }

    /// Escape sequences produced since the last call. The app writes them to
    /// stdout before drawing the frame so the virtual placement exists before
    /// placeholder cells arrive.
    pub fn take_pending(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.pending)
    }

    /// Load and queue a preview for a Markdown image target.
    pub fn render_target(
        &mut self,
        target: &str,
        base_dir: &Path,
        max_cols: u16,
        max_rows: u16,
    ) -> ImageOutcome {
        if self.protocol != ImageProtocol::Kitty {
            return ImageOutcome::Unsupported;
        }
        let Some(path) = resolve_image_target(target, base_dir) else {
            return ImageOutcome::Ignored;
        };
        let max_cols = max_cols.clamp(1, MAX_IMAGE_COLS);
        let max_rows = max_rows.clamp(1, MAX_PREVIEW_ROWS);
        self.load_preview(&path, max_cols, max_rows)
    }

    fn load_preview(&mut self, path: &Path, max_cols: u16, max_rows: u16) -> ImageOutcome {
        let metadata = match std::fs::metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return ImageOutcome::Failed(format!("no such file: {}", path.display()));
            }
            Err(error) => {
                return ImageOutcome::Failed(format!("{}: {error}", path.display()));
            }
        };
        if !metadata.is_file() {
            return ImageOutcome::Failed(format!("not a file: {}", path.display()));
        }
        if metadata.len() > MAX_IMAGE_FILE_BYTES {
            return ImageOutcome::Failed(format!(
                "{} is larger than {} MiB",
                path.display(),
                MAX_IMAGE_FILE_BYTES / (1024 * 1024)
            ));
        }
        let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let modified_nanos = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|duration| duration.as_nanos());
        let key = CacheKey {
            path: canonical,
            len: metadata.len(),
            modified_nanos,
            max_cols,
            max_rows,
        };
        if let Some(render) = self.entries.get(&key) {
            return ImageOutcome::Rendered(render.clone());
        }
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) => {
                return ImageOutcome::Failed(format!("{}: {error}", path.display()));
            }
        };
        let reader = match image::ImageReader::new(Cursor::new(&bytes)).with_guessed_format() {
            Ok(reader) => reader,
            Err(error) => {
                return ImageOutcome::Failed(format!("{}: {error}", path.display()));
            }
        };
        let decoded = match reader.decode() {
            Ok(decoded) => decoded,
            Err(error) => {
                return ImageOutcome::Failed(format!("cannot decode {}: {error}", path.display()));
            }
        };
        let source_width = decoded.width();
        let source_height = decoded.height();
        if source_width == 0 || source_height == 0 {
            return ImageOutcome::Failed(format!("empty image: {}", path.display()));
        }
        let (cols, rows, resized_width, resized_height) = fit_cells(
            source_width,
            source_height,
            max_cols,
            max_rows,
            self.cell_pixels,
        );
        let rgba = decoded.to_rgba8();
        let resized = if (resized_width, resized_height) != (source_width, source_height) {
            image::imageops::resize(&rgba, resized_width, resized_height, FilterType::Triangle)
        } else {
            rgba
        };
        let mut png = Vec::new();
        if let Err(error) = image::DynamicImage::ImageRgba8(resized)
            .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
        {
            return ImageOutcome::Failed(format!("cannot encode {}: {error}", path.display()));
        }
        self.evict_if_full();
        let id = self.allocate_id();
        self.pending.push(kitty_transmit(id, cols, rows, &png));
        let render = ImageRender {
            id,
            cols,
            rows,
            source_width,
            source_height,
        };
        self.entries.insert(key.clone(), render.clone());
        self.order.push_back(key);
        ImageOutcome::Rendered(render)
    }

    fn allocate_id(&mut self) -> u32 {
        let id = self.next_id.max(1);
        self.next_id = if id >= 0x00FF_FFFF { 1 } else { id + 1 };
        id
    }

    fn evict_if_full(&mut self) {
        while self.entries.len() >= MAX_CACHE_ENTRIES {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(render) = self.entries.remove(&oldest) {
                self.pending.push(kitty_delete(render.id));
            }
        }
    }
}

fn terminal_cell_pixels() -> (u32, u32) {
    let size = crossterm::terminal::window_size();
    match size {
        Ok(window)
            if window.columns > 0 && window.rows > 0 && window.width > 0 && window.height > 0 =>
        {
            let width = u32::from(window.width) / u32::from(window.columns);
            let height = u32::from(window.height) / u32::from(window.rows);
            if width > 0 && height > 0 {
                (width, height)
            } else {
                default_cell_pixels()
            }
        }
        _ => default_cell_pixels(),
    }
}

fn default_cell_pixels() -> (u32, u32) {
    // A typical monospace cell is about twice as tall as it is wide. Used when
    // the terminal cannot report pixel dimensions (for example tmux or a
    // non-tty test backend).
    (10, 20)
}

/// Fit an image into a cell grid without upscaling, preserving aspect ratio.
/// Returns `(cols, rows, resized_pixel_width, resized_pixel_height)`.
fn fit_cells(
    width: u32,
    height: u32,
    max_cols: u16,
    max_rows: u16,
    cell_pixels: (u32, u32),
) -> (u16, u16, u32, u32) {
    let cell_width = f64::from(cell_pixels.0.max(1));
    let cell_height = f64::from(cell_pixels.1.max(1));
    let max_width_px = f64::from(max_cols.max(1)) * cell_width;
    let max_height_px = f64::from(max_rows.max(1)) * cell_height;
    let scale = (max_width_px / f64::from(width))
        .min(max_height_px / f64::from(height))
        .min(1.0);
    let display_width_px = (f64::from(width) * scale).max(1.0);
    let display_height_px = (f64::from(height) * scale).max(1.0);
    let cols =
        ((display_width_px / cell_width).ceil() as u32).clamp(1, u32::from(max_cols.max(1))) as u16;
    let rows = ((display_height_px / cell_height).ceil() as u32)
        .clamp(1, u32::from(max_rows.max(1))) as u16;
    let resized_width = display_width_px.round().max(1.0) as u32;
    let resized_height = display_height_px.round().max(1.0) as u32;
    (cols, rows, resized_width, resized_height)
}

/// Build the Kitty APC sequence(s) that transmit a PNG with a virtual
/// placement sized to `cols` x `rows` cells. The payload is chunked at 4096
/// base64 bytes as the protocol requires.
pub fn kitty_transmit(id: u32, cols: u16, rows: u16, png: &[u8]) -> Vec<u8> {
    let encoded = BASE64.encode(png);
    let chunks: Vec<&[u8]> = encoded.as_bytes().chunks(KITTY_CHUNK_BYTES).collect();
    let mut out = Vec::with_capacity(encoded.len() + chunks.len() * 32);
    for (index, chunk) in chunks.iter().enumerate() {
        let more = if index + 1 == chunks.len() { 0 } else { 1 };
        out.extend_from_slice(b"\x1b_G");
        if index == 0 {
            let control = format!("a=T,f=100,t=d,q=2,U=1,i={id},c={cols},r={rows},m={more}");
            out.extend_from_slice(control.as_bytes());
        } else {
            out.extend_from_slice(format!("m={more}").as_bytes());
        }
        out.push(b';');
        out.extend_from_slice(chunk);
        out.extend_from_slice(b"\x1b\\");
    }
    out
}

/// Delete one image and its placements so an evicted preview releases terminal
/// memory. Quiet mode keeps the terminal from answering on stdin.
pub fn kitty_delete(id: u32) -> Vec<u8> {
    format!("\x1b_Ga=d,d=I,q=2,i={id}\x1b\\").into_bytes()
}

/// Save raw RGBA clipboard pixels as a PNG under `dir` and return its path.
/// The file name is unique per paste, so a later paste never replaces the
/// image a transcript preview still points at.
pub fn save_rgba_png(dir: &Path, width: u32, height: u32, rgba: &[u8]) -> Result<PathBuf, String> {
    if width == 0 || height == 0 {
        return Err("image has zero size".to_string());
    }
    let expected = usize::try_from(width)
        .ok()
        .and_then(|width| {
            usize::try_from(height)
                .ok()
                .and_then(|height| width.checked_mul(height))
        })
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| "image dimensions are too large".to_string())?;
    if rgba.len() != expected {
        return Err(format!(
            "expected {expected} RGBA bytes, got {}",
            rgba.len()
        ));
    }
    let image = image::RgbaImage::from_raw(width, height, rgba.to_vec())
        .ok_or_else(|| "invalid image dimensions".to_string())?;
    std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    static NEXT_PASTE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let stamp = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let sequence = NEXT_PASTE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = dir.join(format!("clipboard-{stamp}-{sequence}.png"));
    image::DynamicImage::ImageRgba8(image)
        .save_with_format(&path, image::ImageFormat::Png)
        .map_err(|error| error.to_string())?;
    Ok(path)
}

/// Kitty's row/column diacritics, indexed by the zero-based cell coordinate.
/// Derived from UnicodeData.txt combining class 230 marks without
/// decompositions; this is the exact table from Kitty's
/// `rowcolumn-diacritics.txt`.
const DIACRITICS: &[char] = &[
    '\u{0305}',
    '\u{030D}',
    '\u{030E}',
    '\u{0310}',
    '\u{0312}',
    '\u{033D}',
    '\u{033E}',
    '\u{033F}',
    '\u{0346}',
    '\u{034A}',
    '\u{034B}',
    '\u{034C}',
    '\u{0350}',
    '\u{0351}',
    '\u{0352}',
    '\u{0357}',
    '\u{035B}',
    '\u{0363}',
    '\u{0364}',
    '\u{0365}',
    '\u{0366}',
    '\u{0367}',
    '\u{0368}',
    '\u{0369}',
    '\u{036A}',
    '\u{036B}',
    '\u{036C}',
    '\u{036D}',
    '\u{036E}',
    '\u{036F}',
    '\u{0483}',
    '\u{0484}',
    '\u{0485}',
    '\u{0486}',
    '\u{0487}',
    '\u{0592}',
    '\u{0593}',
    '\u{0594}',
    '\u{0595}',
    '\u{0597}',
    '\u{0598}',
    '\u{0599}',
    '\u{059C}',
    '\u{059D}',
    '\u{059E}',
    '\u{059F}',
    '\u{05A0}',
    '\u{05A1}',
    '\u{05A8}',
    '\u{05A9}',
    '\u{05AB}',
    '\u{05AC}',
    '\u{05AF}',
    '\u{05C4}',
    '\u{0610}',
    '\u{0611}',
    '\u{0612}',
    '\u{0613}',
    '\u{0614}',
    '\u{0615}',
    '\u{0616}',
    '\u{0617}',
    '\u{0657}',
    '\u{0658}',
    '\u{0659}',
    '\u{065A}',
    '\u{065B}',
    '\u{065D}',
    '\u{065E}',
    '\u{06D6}',
    '\u{06D7}',
    '\u{06D8}',
    '\u{06D9}',
    '\u{06DA}',
    '\u{06DB}',
    '\u{06DC}',
    '\u{06DF}',
    '\u{06E0}',
    '\u{06E1}',
    '\u{06E2}',
    '\u{06E4}',
    '\u{06E7}',
    '\u{06E8}',
    '\u{06EB}',
    '\u{06EC}',
    '\u{0730}',
    '\u{0732}',
    '\u{0733}',
    '\u{0735}',
    '\u{0736}',
    '\u{073A}',
    '\u{073D}',
    '\u{073F}',
    '\u{0740}',
    '\u{0741}',
    '\u{0743}',
    '\u{0745}',
    '\u{0747}',
    '\u{0749}',
    '\u{074A}',
    '\u{07EB}',
    '\u{07EC}',
    '\u{07ED}',
    '\u{07EE}',
    '\u{07EF}',
    '\u{07F0}',
    '\u{07F1}',
    '\u{07F3}',
    '\u{0816}',
    '\u{0817}',
    '\u{0818}',
    '\u{0819}',
    '\u{081B}',
    '\u{081C}',
    '\u{081D}',
    '\u{081E}',
    '\u{081F}',
    '\u{0820}',
    '\u{0821}',
    '\u{0822}',
    '\u{0823}',
    '\u{0825}',
    '\u{0826}',
    '\u{0827}',
    '\u{0829}',
    '\u{082A}',
    '\u{082B}',
    '\u{082C}',
    '\u{082D}',
    '\u{0951}',
    '\u{0953}',
    '\u{0954}',
    '\u{0F82}',
    '\u{0F83}',
    '\u{0F86}',
    '\u{0F87}',
    '\u{135D}',
    '\u{135E}',
    '\u{135F}',
    '\u{17DD}',
    '\u{193A}',
    '\u{1A17}',
    '\u{1A75}',
    '\u{1A76}',
    '\u{1A77}',
    '\u{1A78}',
    '\u{1A79}',
    '\u{1A7A}',
    '\u{1A7B}',
    '\u{1A7C}',
    '\u{1B6B}',
    '\u{1B6D}',
    '\u{1B6E}',
    '\u{1B6F}',
    '\u{1B70}',
    '\u{1B71}',
    '\u{1B72}',
    '\u{1B73}',
    '\u{1CD0}',
    '\u{1CD1}',
    '\u{1CD2}',
    '\u{1CDA}',
    '\u{1CDB}',
    '\u{1CE0}',
    '\u{1DC0}',
    '\u{1DC1}',
    '\u{1DC3}',
    '\u{1DC4}',
    '\u{1DC5}',
    '\u{1DC6}',
    '\u{1DC7}',
    '\u{1DC8}',
    '\u{1DC9}',
    '\u{1DCB}',
    '\u{1DCC}',
    '\u{1DD1}',
    '\u{1DD2}',
    '\u{1DD3}',
    '\u{1DD4}',
    '\u{1DD5}',
    '\u{1DD6}',
    '\u{1DD7}',
    '\u{1DD8}',
    '\u{1DD9}',
    '\u{1DDA}',
    '\u{1DDB}',
    '\u{1DDC}',
    '\u{1DDD}',
    '\u{1DDE}',
    '\u{1DDF}',
    '\u{1DE0}',
    '\u{1DE1}',
    '\u{1DE2}',
    '\u{1DE3}',
    '\u{1DE4}',
    '\u{1DE5}',
    '\u{1DE6}',
    '\u{1DFE}',
    '\u{20D0}',
    '\u{20D1}',
    '\u{20D4}',
    '\u{20D5}',
    '\u{20D6}',
    '\u{20D7}',
    '\u{20DB}',
    '\u{20DC}',
    '\u{20E1}',
    '\u{20E7}',
    '\u{20E9}',
    '\u{20F0}',
    '\u{2CEF}',
    '\u{2CF0}',
    '\u{2CF1}',
    '\u{2DE0}',
    '\u{2DE1}',
    '\u{2DE2}',
    '\u{2DE3}',
    '\u{2DE4}',
    '\u{2DE5}',
    '\u{2DE6}',
    '\u{2DE7}',
    '\u{2DE8}',
    '\u{2DE9}',
    '\u{2DEA}',
    '\u{2DEB}',
    '\u{2DEC}',
    '\u{2DED}',
    '\u{2DEE}',
    '\u{2DEF}',
    '\u{2DF0}',
    '\u{2DF1}',
    '\u{2DF2}',
    '\u{2DF3}',
    '\u{2DF4}',
    '\u{2DF5}',
    '\u{2DF6}',
    '\u{2DF7}',
    '\u{2DF8}',
    '\u{2DF9}',
    '\u{2DFA}',
    '\u{2DFB}',
    '\u{2DFC}',
    '\u{2DFD}',
    '\u{2DFE}',
    '\u{2DFF}',
    '\u{A66F}',
    '\u{A67C}',
    '\u{A67D}',
    '\u{A6F0}',
    '\u{A6F1}',
    '\u{A8E0}',
    '\u{A8E1}',
    '\u{A8E2}',
    '\u{A8E3}',
    '\u{A8E4}',
    '\u{A8E5}',
    '\u{A8E6}',
    '\u{A8E7}',
    '\u{A8E8}',
    '\u{A8E9}',
    '\u{A8EA}',
    '\u{A8EB}',
    '\u{A8EC}',
    '\u{A8ED}',
    '\u{A8EE}',
    '\u{A8EF}',
    '\u{A8F0}',
    '\u{A8F1}',
    '\u{AAB0}',
    '\u{AAB2}',
    '\u{AAB3}',
    '\u{AAB7}',
    '\u{AAB8}',
    '\u{AABE}',
    '\u{AABF}',
    '\u{AAC1}',
    '\u{FE20}',
    '\u{FE21}',
    '\u{FE22}',
    '\u{FE23}',
    '\u{FE24}',
    '\u{FE25}',
    '\u{FE26}',
    '\u{10A0F}',
    '\u{10A38}',
    '\u{1D185}',
    '\u{1D186}',
    '\u{1D187}',
    '\u{1D188}',
    '\u{1D189}',
    '\u{1D1AA}',
    '\u{1D1AB}',
    '\u{1D1AC}',
    '\u{1D1AD}',
    '\u{1D242}',
    '\u{1D243}',
    '\u{1D244}',
];

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use unicode_width::UnicodeWidthStr;

    fn tiny_png(width: u32, height: u32) -> Vec<u8> {
        let image = image::RgbaImage::from_pixel(width, height, image::Rgba([250, 178, 131, 255]));
        let mut png = Vec::new();
        image
            .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
            .expect("encode test PNG");
        png
    }

    fn write_png(dir: &Path, name: &str, width: u32, height: u32) -> PathBuf {
        let path = dir.join(name);
        let mut file = std::fs::File::create(&path).expect("create test image");
        file.write_all(&tiny_png(width, height))
            .expect("write test image");
        path
    }

    #[test]
    fn ghostty_environment_selects_kitty_and_other_terminals_stay_text_only() {
        let ghostty = ImageProtocol::from_env(|name| match name {
            "TERM_PROGRAM" => Some("ghostty".to_string()),
            "GHOSTTY_RESOURCES_DIR" => Some("/app/ghostty".to_string()),
            _ => None,
        });
        assert_eq!(ghostty, ImageProtocol::Kitty);

        let xterm = ImageProtocol::from_env(|name| match name {
            "TERM" => Some("xterm-256color".to_string()),
            "TERM_PROGRAM" => Some("Apple_Terminal".to_string()),
            _ => None,
        });
        assert_eq!(xterm, ImageProtocol::None);

        let override_off = ImageProtocol::from_env(|name| match name {
            "INTRON_IMAGE_PROTOCOL" => Some("none".to_string()),
            "TERM_PROGRAM" => Some("ghostty".to_string()),
            _ => None,
        });
        assert_eq!(override_off, ImageProtocol::None);

        let override_on = ImageProtocol::from_env(|name| match name {
            "INTRON_IMAGE_PROTOCOL" => Some("kitty".to_string()),
            _ => None,
        });
        assert_eq!(override_on, ImageProtocol::Kitty);
    }

    #[test]
    fn standalone_markdown_images_parse_plain_angle_and_title_targets() {
        let plain = parse_standalone_image("  ![a cat](images/cat.png)  ").expect("parse");
        assert_eq!(plain.alt, "a cat");
        assert_eq!(plain.target, "images/cat.png");

        let title = parse_standalone_image("![logo](logo.png \"The logo\")").expect("parse");
        assert_eq!(title.target, "logo.png");

        let angle = parse_standalone_image("![shot](<my images/shot 1.png>)").expect("parse");
        assert_eq!(angle.target, "my images/shot 1.png");

        assert!(parse_standalone_image("before ![x](a.png)").is_none());
        assert!(parse_standalone_image("![x](a.png) trailing").is_none());
        assert!(parse_standalone_image("![x](a.png \"unterminated)").is_none());
    }

    #[test]
    fn image_targets_resolve_locally_and_skip_remote_urls() {
        let base = Path::new("/tmp/project");
        assert_eq!(
            resolve_image_target("assets/cat.png", base),
            Some(PathBuf::from("/tmp/project/assets/cat.png"))
        );
        assert_eq!(
            resolve_image_target("my%20cat.png", base),
            Some(PathBuf::from("/tmp/project/my cat.png"))
        );
        assert_eq!(
            resolve_image_target("file:///tmp/a%20b.png", base),
            Some(PathBuf::from("/tmp/a b.png"))
        );
        assert_eq!(
            resolve_image_target("https://example.com/a.png", base),
            None
        );
        assert_eq!(
            resolve_image_target("data:image/png;base64,AAAA", base),
            None
        );
    }

    #[test]
    fn a_png_is_transmitted_as_a_chunked_kitty_virtual_placement() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = write_png(dir.path(), "tiny.png", 40, 20);
        let mut gallery = ImageGallery::with_protocol(ImageProtocol::Kitty, (10, 20));
        let outcome = gallery.render_target(
            path.to_str().expect("utf8 path"),
            dir.path(),
            80,
            MAX_IMAGE_ROWS,
        );
        let ImageOutcome::Rendered(render) = outcome else {
            panic!("expected preview, got {outcome:?}");
        };
        assert_eq!((render.source_width, render.source_height), (40, 20));
        assert_eq!((render.cols, render.rows), (4, 1));
        assert_eq!(render.id, 1);
        assert_eq!(render.color(), Color::Rgb(0, 0, 1));

        let pending = gallery.take_pending();
        assert_eq!(pending.len(), 1, "one transmit sequence for one image");
        let sequence = String::from_utf8(pending[0].clone()).expect("APC is ascii");
        assert!(sequence.starts_with("\x1b_Ga=T,f=100,t=d,q=2,U=1,i=1,c=4,r=1,m="));
        assert!(sequence.contains(";iVBORw0KGgo"), "PNG signature in base64");
        assert!(sequence.ends_with("\x1b\\"));
        assert!(gallery.take_pending().is_empty());

        // A second request for the same target and grid reuses the image id
        // and does not retransmit the pixels.
        let again = gallery.render_target(
            path.to_str().expect("utf8 path"),
            dir.path(),
            80,
            MAX_IMAGE_ROWS,
        );
        assert_eq!(again, ImageOutcome::Rendered(render.clone()));
        assert!(gallery.take_pending().is_empty());
    }

    #[test]
    fn placeholders_carry_row_and_column_diacritics_and_single_cell_width() {
        let render = ImageRender {
            id: 0x12_3456,
            cols: 2,
            rows: 2,
            source_width: 20,
            source_height: 20,
        };
        assert_eq!(render.color(), Color::Rgb(0x12, 0x34, 0x56));
        assert_eq!(
            render.cell_symbol(0, 0).expect("symbol"),
            "\u{10EEEE}\u{0305}\u{0305}"
        );
        assert_eq!(
            render.cell_symbol(0, 1).expect("symbol"),
            "\u{10EEEE}\u{0305}\u{030D}"
        );
        assert_eq!(
            render.cell_symbol(1, 0).expect("symbol"),
            "\u{10EEEE}\u{030D}\u{0305}"
        );
        for symbol in ["\u{10EEEE}\u{0305}\u{0305}", "\u{10EEEE}\u{030D}\u{030D}"] {
            assert_eq!(
                UnicodeWidthStr::width(symbol),
                1,
                "combining marks are zero-width"
            );
        }
        let lines = render.placeholder_lines();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].spans.len(), 2);
    }

    #[test]
    fn a_wide_image_fits_the_cell_grid_without_upscaling() {
        // 1000x500 at 10x20 cell pixels scales to 80x40 cells -> capped by rows
        // at 2 rows? The aspect preserved scale is limited by height: 2 rows
        // = 40px -> scale 0.08 -> 80x40px -> 8x2 cells.
        let (cols, rows, width, height) = fit_cells(1000, 500, 80, 2, (10, 20));
        assert_eq!((cols, rows), (8, 2));
        assert_eq!((width, height), (80, 40));

        // A tiny image is not blown up past its pixels but occupies one cell.
        let (cols, rows, width, height) = fit_cells(8, 8, 80, 16, (10, 20));
        assert_eq!((cols, rows), (1, 1));
        assert_eq!((width, height), (8, 8));
    }

    #[test]
    fn unsupported_remote_missing_and_undecodable_targets_are_distinguished() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("missing.png");
        let mut none = ImageGallery::with_protocol(ImageProtocol::None, (10, 20));
        assert_eq!(
            none.render_target(
                missing.to_str().expect("path"),
                dir.path(),
                80,
                MAX_IMAGE_ROWS
            ),
            ImageOutcome::Unsupported
        );

        let mut kitty = ImageGallery::with_protocol(ImageProtocol::Kitty, (10, 20));
        assert_eq!(
            kitty.render_target("https://example.com/a.png", dir.path(), 80, MAX_IMAGE_ROWS),
            ImageOutcome::Ignored
        );
        let missing_outcome = kitty.render_target(
            missing.to_str().expect("path"),
            dir.path(),
            80,
            MAX_IMAGE_ROWS,
        );
        assert!(matches!(
            missing_outcome,
            ImageOutcome::Failed(ref reason) if reason.contains("no such file")
        ));

        let bad = dir.path().join("bad.png");
        std::fs::write(&bad, b"not an image").expect("write bad image");
        let bad_outcome =
            kitty.render_target(bad.to_str().expect("path"), dir.path(), 80, MAX_IMAGE_ROWS);
        assert!(matches!(
            bad_outcome,
            ImageOutcome::Failed(ref reason) if reason.contains("cannot decode")
        ));
    }

    #[test]
    fn kitty_payloads_are_split_on_4096_byte_base64_boundaries() {
        let png = vec![255u8; 9000];
        let sequence = kitty_transmit(7, 10, 4, &png);
        let text = String::from_utf8(sequence).expect("ascii");
        let chunks: Vec<&str> = text
            .split("\x1b\\")
            .filter(|part| !part.is_empty())
            .collect();
        assert_eq!(chunks.len(), 3);
        assert!(chunks[0].starts_with("\x1b_Ga=T,f=100,t=d,q=2,U=1,i=7,c=10,r=4,m=1;"));
        assert!(chunks[1].starts_with("\x1b_Gm=1;"));
        assert!(chunks[2].starts_with("\x1b_Gm=0;"));
        for chunk in &chunks {
            let payload = chunk.split_once(';').expect("payload").1;
            assert!(payload.len() <= 4096);
            assert_eq!(payload.len() % 4, 0);
        }
        assert_eq!(kitty_delete(7), b"\x1b_Ga=d,d=I,q=2,i=7\x1b\\");
    }

    #[test]
    fn clipboard_rgba_is_saved_as_a_unique_png_that_can_be_previewed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let rgba = [250u8, 178, 131, 255].repeat(4);
        let first = save_rgba_png(dir.path(), 2, 2, &rgba).expect("save clipboard image");
        let second = save_rgba_png(dir.path(), 2, 2, &rgba).expect("save second clipboard image");
        assert_ne!(first, second, "a paste never overwrites an earlier preview");
        assert!(first.exists() && second.exists());
        let decoded = image::open(&first).expect("decode saved PNG").to_rgba8();
        assert_eq!(decoded.dimensions(), (2, 2));
        assert_eq!(decoded.into_raw(), rgba);

        let mut gallery = ImageGallery::with_protocol(ImageProtocol::Kitty, (10, 20));
        let outcome = gallery.render_target(
            first.to_str().expect("path"),
            dir.path(),
            80,
            MAX_IMAGE_ROWS,
        );
        assert!(matches!(outcome, ImageOutcome::Rendered(_)));
        assert!(
            save_rgba_png(dir.path(), 2, 2, &[1, 2, 3]).is_err(),
            "a truncated buffer is rejected before writing"
        );
    }

    #[test]
    fn cache_evicts_the_oldest_image_and_deletes_its_terminal_storage() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut gallery = ImageGallery::with_protocol(ImageProtocol::Kitty, (10, 20));
        for index in 0..MAX_CACHE_ENTRIES {
            let path = write_png(dir.path(), &format!("{index}.png"), 10, 10);
            let outcome =
                gallery.render_target(path.to_str().expect("path"), dir.path(), 80, MAX_IMAGE_ROWS);
            assert!(matches!(outcome, ImageOutcome::Rendered(_)));
        }
        let _ = gallery.take_pending();
        let extra = write_png(dir.path(), "extra.png", 10, 10);
        let outcome = gallery.render_target(
            extra.to_str().expect("path"),
            dir.path(),
            80,
            MAX_IMAGE_ROWS,
        );
        assert!(matches!(outcome, ImageOutcome::Rendered(_)));
        let pending = gallery.take_pending();
        assert_eq!(pending.len(), 2, "one delete + one transmit");
        assert_eq!(pending[0], kitty_delete(1));
    }
}

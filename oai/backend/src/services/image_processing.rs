//! Image decoding/normalization for large inputs. No DB, no storage, no network —
//! just bytes in, normalized JPEG + metadata out.
//!
//! Every resize/reencode is delegated to the `vipsthumbnail` / `vipsheader` CLI tools
//! (package `libvips-tools`), spawned as subprocesses rather than linked in-process.
//! libvips itself still streams large images in tiles/strips rather than loading the
//! full decoded pixel buffer into RAM, preventing OOM kills on large inputs (e.g. 48 MP
//! camera shots) — but doing that work in a child process means a crash or runaway
//! allocation there can't take the whole server down with it. All subprocess spawns in
//! this module (vips*, ffmpeg) are serialized through the gate in [`super::subprocess`] so at
//! most one runs at a time, bounding worst-case CPU/RAM on the pod regardless of request
//! concurrency.
//!
//! The functions here are **synchronous and blocking**. From async code call the `*_async`
//! variants, which run them on the blocking pool (see [`super::subprocess::blocking`]).

use std::{io::Cursor, path::Path, process::Command};

use sha2::{Digest, Sha256};

use crate::error::AppError;

use super::subprocess::{TempFile, blocking, run_gated};

pub const MAX_IMAGE_EDGE: u32 = 1920;
/// Longest edge kept for image-generation outputs. Higher than [`MAX_IMAGE_EDGE`] so the
/// larger size presets (up to 2048) are stored as generated; anything beyond is still
/// shrunk, bounding storage and the cost of serving the file.
pub const MAX_GENERATED_EDGE: u32 = 4096;
/// Effectively "no cap" for [`vips_thumbnail`]'s shrink-only (`>`) box size — used for
/// outputs where downscaling to [`MAX_IMAGE_EDGE`] would defeat the point of the tool
/// (e.g. img-utils upscale). Large enough that no realistic image exceeds it, so it's a
/// no-op box for anything that would actually get stored.
pub const NO_MAX_EDGE: u32 = 100_000;
pub const THUMBNAIL_MAX_EDGE: u32 = 384;
pub const JPEG_QUALITY: u8 = 90;
/// Max raw upload size (must match `DefaultBodyLimit` on `POST /api/images/upload`).
pub const MAX_UPLOAD_BYTES: usize = 32 * 1024 * 1024;
/// JPEG inputs at or above this byte size bypass decode + re-encode (see [`process_image`]).
pub const MAX_TRANSCODE_BYTES: usize = 8 * 1024 * 1024;
/// JPEG inputs with any dimension above this also bypass decode + re-encode.
pub const MAX_TRANSCODE_EDGE: u32 = 6000;

pub struct ProcessedImage {
    pub bytes: Vec<u8>,
    pub content_type: String,
    pub width: i32,
    pub height: i32,
    pub original_width: Option<i32>,
    pub original_height: Option<i32>,
    pub original_bytes: Option<i64>,
    pub rescaled: bool,
    pub reencoded: bool,
    pub exif_orientation: Option<i32>,
    pub sha256: String,
    pub thumbnail_bytes: Vec<u8>,
}

/// Like [`process_image`], then writes the job prompt into EXIF `ImageDescription`
/// (generated / OffloadMQ outputs only). `max_edge` caps the stored resolution — pass
/// [`MAX_IMAGE_EDGE`] for the standard cap, or [`NO_MAX_EDGE`] for a tool whose whole
/// purpose is to exceed it (e.g. img-utils upscale), where crushing the result back
/// down would throw away the work the tool just did.
///
/// `exif_source` is the image this output was derived from (an img-utils input). Its
/// EXIF is carried over (see [`CarriedExif`]), and because the original's own
/// `ImageDescription` — typically the prompt that made it — is worth more than the
/// tool's name, `prompt` is only embedded when the source did not supply one.
pub fn process_generated_image(
    bytes: Vec<u8>,
    content_type_hint: Option<String>,
    prompt: &str,
    max_edge: u32,
    exif_source: Option<&Vec<u8>>,
) -> Result<ProcessedImage, AppError> {
    let trimmed = prompt.trim();
    let mut out = process_image_capped(bytes, content_type_hint, max_edge)?;
    let mut changed = false;
    if let Some(carried) = exif_source.and_then(CarriedExif::extract) {
        // Best effort: the transform's pixels are the deliverable, its metadata a bonus.
        match carried.apply_to_jpeg(&mut out.bytes) {
            Ok(()) => changed = true,
            Err(e) => tracing::warn!("could not carry source EXIF onto output: {e:?}"),
        }
    }
    if !trimmed.is_empty() && exif_image_description(&out.bytes).is_none() {
        embed_prompt_exif(&mut out.bytes, trimmed)?;
        // Confirm little_exif wrote a readable ImageDescription tag (kamadak-exif reader).
        if exif_image_description(&out.bytes).is_none() {
            return Err(AppError::Internal(
                "EXIF ImageDescription missing after embed".into(),
            ));
        }
        changed = true;
    }
    if changed {
        out.sha256 = sha256_hex(&out.bytes);
    }
    Ok(out)
}

/// [`process_image`] for a user upload: additionally keeps the original's EXIF
/// (camera, dates, GPS, and the `ImageDescription` a generator may have written) on the
/// stored copy, so a later Image Tools run can hand it on to its output. Orientation is
/// still baked into the pixels and dropped — see [`CarriedExif`]. Oversized JPEGs are
/// stored verbatim and therefore keep everything already.
pub fn process_upload(
    bytes: Vec<u8>,
    content_type_hint: Option<String>,
) -> Result<ProcessedImage, AppError> {
    let carried = CarriedExif::extract(&bytes);
    let mut out = process_image(bytes, content_type_hint)?;
    if let Some(carried) = carried.filter(|_| out.reencoded) {
        match carried.apply_to_jpeg(&mut out.bytes) {
            Ok(()) => out.sha256 = sha256_hex(&out.bytes),
            Err(e) => tracing::warn!("could not keep upload EXIF: {e:?}"),
        }
    }
    Ok(out)
}

/// Decodes arbitrary input via `vipsthumbnail`, applies EXIF orientation, downscales to
/// `MAX_IMAGE_EDGE` if needed, encodes as JPEG (quality 90), and builds a thumbnail.
///
/// EXIF orientation is always baked into the pixel data and stripped from the output, so
/// viewers never need to apply a rotation transform on the stored file.
pub fn process_image(
    bytes: Vec<u8>,
    content_type_hint: Option<String>,
) -> Result<ProcessedImage, AppError> {
    process_image_capped(bytes, content_type_hint, MAX_IMAGE_EDGE)
}

/// Like [`process_image`], but downscales to `max_edge` instead of the default
/// [`MAX_IMAGE_EDGE`]. See [`process_generated_image`].
pub fn process_image_capped(
    bytes: Vec<u8>,
    // Kept as a forward-compatible hint; the format is auto-detected from magic bytes below.
    _content_type_hint: Option<String>,
    max_edge: u32,
) -> Result<ProcessedImage, AppError> {
    if bytes.is_empty() {
        return Err(AppError::BadRequest("empty image".into()));
    }
    if bytes.len() > MAX_UPLOAD_BYTES {
        return Err(AppError::BadRequest("image exceeds 32MB limit".into()));
    }

    let original_len = bytes.len();
    // Record the original EXIF tag for metadata storage before decoding.
    let exif_orientation_val = exif_orientation_int(&bytes);

    let input = TempFile::write(&bytes, ".bin")?;

    // Header-only read (no pixels decoded) for the raw, pre-rotation dimensions.
    let raw_w = vips_header_dim(&input.0, "width")?;
    let raw_h = vips_header_dim(&input.0, "height")?;
    // Orientations 5-8 carry a 90/270 degree rotation component, which swaps the axes
    // once baked into pixels. 1-4 are mirror/180-degree only and don't swap.
    let (ow, oh) = match exif_orientation_val {
        Some(5..=8) => (raw_h, raw_w),
        _ => (raw_w, raw_h),
    };

    // Bypass decode + re-encode for oversized JPEG inputs: resizing/encoding pulls every
    // pixel through the pipeline, and a 48 MP / multi-MB photo can exceed pod memory. For
    // big JPEGs we store the original bytes verbatim (no resize, no re-encode) and build
    // only a shrink-on-load thumbnail. Non-JPEG inputs are always transcoded because the
    // pipeline requires JPEG output.
    if is_jpeg_magic(&bytes)
        && (original_len > MAX_TRANSCODE_BYTES || ow.max(oh) > MAX_TRANSCODE_EDGE)
    {
        let (thumbnail_bytes, _, _) = vips_thumbnail(&input.0, THUMBNAIL_MAX_EDGE, JPEG_QUALITY)?;
        let sha256 = sha256_hex(&bytes);
        return Ok(ProcessedImage {
            bytes,
            content_type: "image/jpeg".to_string(),
            width: ow as i32,
            height: oh as i32,
            original_width: Some(ow as i32),
            original_height: Some(oh as i32),
            original_bytes: Some(original_len as i64),
            rescaled: false,
            reencoded: false,
            exif_orientation: exif_orientation_val,
            sha256,
            thumbnail_bytes,
        });
    }

    // `vipsthumbnail` decodes, auto-rotates, shrinks to fit the box (never upscales —
    // the trailing `>` in the size spec) and strips all metadata in one subprocess call.
    let (encoded, sw, sh) = vips_thumbnail(&input.0, max_edge, JPEG_QUALITY)?;
    let sha256 = sha256_hex(&encoded);
    let (thumbnail_bytes, _, _) = vips_thumbnail(&input.0, THUMBNAIL_MAX_EDGE, JPEG_QUALITY)?;

    Ok(ProcessedImage {
        bytes: encoded,
        content_type: "image/jpeg".to_string(),
        width: sw as i32,
        height: sh as i32,
        original_width: Some(ow as i32),
        original_height: Some(oh as i32),
        original_bytes: Some(original_len as i64),
        rescaled: ow.max(oh) > max_edge,
        reencoded: true,
        exif_orientation: exif_orientation_val,
        sha256,
        thumbnail_bytes,
    })
}

/// Normalizes a background-removal result. Unlike every other stored image, a cutout is
/// usually a *transparent* PNG/WebP, and [`process_image`] would flatten that to JPEG and
/// throw the alpha channel (the whole point of the tool) away. So PNG and WebP bytes are
/// kept verbatim, with a PNG thumbnail that keeps its transparency; anything else (a
/// flattened JPEG result) goes through the normal [`process_image`] path.
///
/// Verbatim means no resize: the agent returns the input's resolution, and the input was
/// already capped to [`MAX_IMAGE_EDGE`] when it was staged.
pub fn process_cutout(bytes: Vec<u8>) -> Result<ProcessedImage, AppError> {
    let content_type = if is_png_magic(&bytes) {
        "image/png"
    } else if is_webp_magic(&bytes) {
        "image/webp"
    } else {
        return process_image(bytes, None);
    };
    if bytes.len() > MAX_UPLOAD_BYTES {
        return Err(AppError::BadRequest("cutout exceeds 32MB limit".into()));
    }

    let suffix = if content_type == "image/png" {
        ".png"
    } else {
        ".webp"
    };
    let input = TempFile::write(&bytes, suffix)?;
    let width = vips_header_dim(&input.0, "width")?;
    let height = vips_header_dim(&input.0, "height")?;
    let thumbnail_bytes = vips_thumbnail_png(&input.0, THUMBNAIL_MAX_EDGE)?;
    let len = bytes.len() as i64;
    Ok(ProcessedImage {
        sha256: sha256_hex(&bytes),
        bytes,
        content_type: content_type.to_string(),
        width: width as i32,
        height: height as i32,
        original_width: Some(width as i32),
        original_height: Some(height as i32),
        original_bytes: Some(len),
        rescaled: false,
        reencoded: false,
        exif_orientation: None,
        thumbnail_bytes,
    })
}

/// Normalize orientation for a source image without changing its pixel dimensions
/// or introducing JPEG compression. Masks and composited outputs are already PNG.
pub async fn process_inpainting_png(
    bytes: Vec<u8>,
    normalize_source: bool,
) -> Result<ProcessedImage, AppError> {
    blocking(move || {
        if bytes.is_empty() || bytes.len() > MAX_UPLOAD_BYTES {
            return Err(AppError::BadRequest("expected an image up to 32MB".into()));
        }
        let bytes = if normalize_source {
            let input = TempFile::write(&bytes, ".bin")?;
            vips_thumbnail_png(&input.0, NO_MAX_EDGE)?
        } else {
            bytes
        };
        if !is_png_magic(&bytes) {
            return Err(AppError::BadRequest("expected a PNG".into()));
        }
        process_cutout(bytes)
    })
    .await
}

/// Whether stored images of this content type may carry transparency — i.e. must be
/// served as stored rather than transcoded to JPEG.
pub fn preserves_alpha(content_type: &str) -> bool {
    matches!(
        content_type.trim().to_ascii_lowercase().as_str(),
        "image/png" | "image/webp"
    )
}

/// The content type of image `bytes`, from magic numbers. Thumbnails are JPEG, except a
/// cutout's, which is PNG to keep its transparency.
pub fn sniff_image_content_type(bytes: &[u8]) -> &'static str {
    if is_png_magic(bytes) {
        "image/png"
    } else if is_webp_magic(bytes) {
        "image/webp"
    } else {
        "image/jpeg"
    }
}

fn is_png_magic(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A])
}

fn is_webp_magic(bytes: &[u8]) -> bool {
    bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP"
}

/// File extensions of image formats [`process_image`] accepts as input.
const IMAGE_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "webp", "gif", "bmp", "tif", "tiff", "heic", "heif", "avif", "jxl",
];

/// The name for a stored image whose bytes are now JPEG: the original image extension
/// (`.png`, `.webp`, …) is replaced by `.jpg`, so `cat.png` becomes `cat.jpg` rather than
/// `cat.png.jpg`. Any other dot in the name (`v2.final`) is part of the stem and stays.
pub fn jpeg_filename(name: &str) -> String {
    let name = name.trim();
    let stem = match name.rsplit_once('.') {
        Some((stem, ext))
            if !stem.is_empty()
                && IMAGE_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()) =>
        {
            stem
        }
        _ => name,
    };
    if stem.is_empty() {
        "image.jpg".to_string()
    } else {
        format!("{stem}.jpg")
    }
}

/// Returns JPEG bytes for API responses when the stored blob is not already JPEG.
pub fn ensure_jpeg_response(bytes: Vec<u8>, content_type: &str) -> Result<Vec<u8>, AppError> {
    if is_jpeg_blob(&bytes, content_type) {
        return Ok(bytes);
    }
    Ok(process_image(bytes, Some(content_type.to_string()))?.bytes)
}

/// Build a thumbnail from an existing main JPEG on disk (backfill path).
pub fn thumbnail_from_main_jpeg(bytes: &[u8]) -> Result<Vec<u8>, AppError> {
    let input = TempFile::write(bytes, ".jpg")?;
    let (thumbnail_bytes, _, _) = vips_thumbnail(&input.0, THUMBNAIL_MAX_EDGE, JPEG_QUALITY)?;
    Ok(thumbnail_bytes)
}

/// Downscale an image to fit `max_edge` (shrink-only) as a JPEG at `quality` — a
/// size-bounded preview, e.g. for embedding in an MCP tool result.
pub fn downscaled_jpeg(bytes: &[u8], max_edge: u32, quality: u8) -> Result<Vec<u8>, AppError> {
    let input = TempFile::write(bytes, ".jpg")?;
    let (jpeg, _, _) = vips_thumbnail(&input.0, max_edge, quality)?;
    Ok(jpeg)
}

/// Extract a JPEG thumbnail from a video blob via ffmpeg (first frame at ~0.5s).
pub fn thumbnail_from_video(bytes: &[u8]) -> Result<Vec<u8>, AppError> {
    if bytes.is_empty() {
        return Err(AppError::BadRequest("empty video".into()));
    }

    let input = TempFile::write(bytes, ".bin")?;
    let output = TempFile::new(".jpg");

    let scale = format!(
        "scale={}:{}:force_original_aspect_ratio=decrease",
        THUMBNAIL_MAX_EDGE, THUMBNAIL_MAX_EDGE
    );
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-hide_banner", "-loglevel", "error", "-ss", "0.5", "-i"])
        .arg(&input.0)
        .args(["-vframes", "1", "-vf", &scale, "-q:v", "2", "-y"])
        .arg(&output.0);
    run_gated(cmd)?;

    let thumb = std::fs::read(&output.0)
        .map_err(|e| AppError::Internal(format!("read ffmpeg thumbnail failed: {e}")))?;

    if !is_jpeg_blob(&thumb, "image/jpeg") {
        return Err(AppError::Internal(
            "ffmpeg did not produce a valid JPEG thumbnail".into(),
        ));
    }
    Ok(thumb)
}

// ── Async entry points ──────────────────────────────────────────────────────
//
// The functions above block for as long as `vipsthumbnail` / `ffmpeg` run (and wait
// on the subprocess gate behind other callers). Async code must use these wrappers,
// which take owned data and run the sync function on the blocking pool.

/// Async [`process_image`].
pub async fn process_image_async(
    bytes: Vec<u8>,
    content_type_hint: Option<String>,
) -> Result<ProcessedImage, AppError> {
    blocking(move || process_image(bytes, content_type_hint)).await
}

/// Async [`process_upload`].
pub async fn process_upload_async(
    bytes: Vec<u8>,
    content_type_hint: Option<String>,
) -> Result<ProcessedImage, AppError> {
    blocking(move || process_upload(bytes, content_type_hint)).await
}

/// Async [`process_cutout`].
pub async fn process_cutout_async(bytes: Vec<u8>) -> Result<ProcessedImage, AppError> {
    blocking(move || process_cutout(bytes)).await
}

/// Async [`process_generated_image`]. `exif_source` is owned because the work outlives
/// the caller's borrow; callers holding a `&Vec<u8>` pass `.cloned()`.
pub async fn process_generated_image_async(
    bytes: Vec<u8>,
    content_type_hint: Option<String>,
    prompt: String,
    max_edge: u32,
    exif_source: Option<Vec<u8>>,
) -> Result<ProcessedImage, AppError> {
    blocking(move || {
        process_generated_image(
            bytes,
            content_type_hint,
            &prompt,
            max_edge,
            exif_source.as_ref(),
        )
    })
    .await
}

/// Async [`ensure_jpeg_response`].
pub async fn ensure_jpeg_response_async(
    bytes: Vec<u8>,
    content_type: String,
) -> Result<Vec<u8>, AppError> {
    blocking(move || ensure_jpeg_response(bytes, &content_type)).await
}

/// Async [`thumbnail_from_main_jpeg`].
pub async fn thumbnail_from_main_jpeg_async(bytes: Vec<u8>) -> Result<Vec<u8>, AppError> {
    blocking(move || thumbnail_from_main_jpeg(&bytes)).await
}

/// Async [`downscaled_jpeg`].
pub async fn downscaled_jpeg_async(
    bytes: Vec<u8>,
    max_edge: u32,
    quality: u8,
) -> Result<Vec<u8>, AppError> {
    blocking(move || downscaled_jpeg(&bytes, max_edge, quality)).await
}

/// Async [`thumbnail_from_video`]. Videos are large and callers usually still need them
/// (to store them), so ownership is handed back instead of forcing a copy:
/// returns `(thumbnail_jpeg, video)`.
pub async fn thumbnail_from_video_async(bytes: Vec<u8>) -> Result<(Vec<u8>, Vec<u8>), AppError> {
    blocking(move || thumbnail_from_video(&bytes).map(|thumb| (thumb, bytes))).await
}

pub fn is_jpeg_blob(bytes: &[u8], content_type: &str) -> bool {
    let ct = content_type.trim().to_ascii_lowercase();
    if ct != "image/jpeg" && ct != "image/jpg" {
        return false;
    }
    is_jpeg_magic(bytes)
}

/// True if the buffer starts with the JPEG SOI marker, regardless of declared content type.
fn is_jpeg_magic(bytes: &[u8]) -> bool {
    bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF
}

/// Runs `vipsthumbnail` on `input`, shrinking it to fit inside a `max_edge x max_edge`
/// box (aspect preserved, never upscaled) and encoding as JPEG at `quality` with all
/// metadata stripped. Returns the encoded bytes plus the output's actual dimensions,
/// read back via a header-only `vipsheader` call (no full pixel decode).
fn vips_thumbnail(
    input: &Path,
    max_edge: u32,
    quality: u8,
) -> Result<(Vec<u8>, u32, u32), AppError> {
    let out = TempFile::new(".jpg");
    let size = format!("{max_edge}x{max_edge}>");
    let out_arg = format!("{}[Q={quality},strip]", out.0.display());

    let mut cmd = Command::new("vipsthumbnail");
    cmd.arg(input).args(["--size", &size, "-o", &out_arg]);
    run_gated(cmd)?;

    let bytes = std::fs::read(&out.0)
        .map_err(|e| AppError::Internal(format!("read vipsthumbnail output failed: {e}")))?;
    let w = vips_header_dim(&out.0, "width")?;
    let h = vips_header_dim(&out.0, "height")?;
    Ok((bytes, w, h))
}

/// [`vips_thumbnail`] for images with an alpha channel: encodes PNG instead of JPEG, since
/// JPEG has no transparency and would flatten the cutout onto black.
fn vips_thumbnail_png(input: &Path, max_edge: u32) -> Result<Vec<u8>, AppError> {
    let out = TempFile::new(".png");
    let size = format!("{max_edge}x{max_edge}>");
    let out_arg = format!("{}[strip]", out.0.display());

    let mut cmd = Command::new("vipsthumbnail");
    cmd.arg(input).args(["--size", &size, "-o", &out_arg]);
    run_gated(cmd)?;

    std::fs::read(&out.0)
        .map_err(|e| AppError::Internal(format!("read vipsthumbnail output failed: {e}")))
}

/// Header-only dimension read (`vipsheader -f width|height`) — never decodes pixels.
fn vips_header_dim(path: &Path, field: &str) -> Result<u32, AppError> {
    let mut cmd = Command::new("vipsheader");
    cmd.args(["-f", field]).arg(path);
    let output = run_gated(cmd)?;
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse::<u32>()
        .map_err(|e| AppError::Internal(format!("vipsheader parse failed: {e}")))
}

/// Returns the raw EXIF orientation tag value (1–8), or None if absent / unreadable.
fn exif_orientation_int(bytes: &[u8]) -> Option<i32> {
    let mut cursor = Cursor::new(bytes);
    let exif = exif::Reader::new()
        .continue_on_error(true)
        .read_from_container(&mut cursor)
        .ok()?;
    exif.get_field(exif::Tag::Orientation, exif::In::PRIMARY)
        .and_then(|f| f.value.get_uint(0))
        .and_then(|v| i32::try_from(v).ok())
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

const EXIF_DESCRIPTION_MAX_CHARS: usize = 2000;

fn embed_prompt_exif(jpeg: &mut Vec<u8>, prompt: &str) -> Result<(), AppError> {
    use little_exif::{exif_tag::ExifTag, filetype::FileExtension, metadata::Metadata};

    if !is_jpeg_blob(jpeg, "image/jpeg") {
        return Err(AppError::Internal(
            "embed_prompt_exif called on non-JPEG bytes".into(),
        ));
    }

    let file_type = FileExtension::JPEG;
    let _ = Metadata::clear_app12_segment(jpeg, file_type);
    let _ = Metadata::clear_app13_segment(jpeg, file_type);

    let description = truncate_exif_text(prompt, EXIF_DESCRIPTION_MAX_CHARS);
    let mut metadata = Metadata::new_from_vec(jpeg, file_type).unwrap_or_else(|_| Metadata::new());
    metadata.set_tag(ExifTag::ImageDescription(description));
    metadata
        .write_to_vec(jpeg, file_type)
        .map_err(|e| AppError::Internal(format!("exif write failed: {e}")))?;
    Ok(())
}

/// EXIF lifted out of an original image so it can be re-applied to a re-encoded copy
/// (`vipsthumbnail` strips everything).
///
/// Only tags describing the *content* survive. Those describing the original file's
/// layout are dropped because they would be wrong or dangling on the copy: orientation
/// (already baked into the pixels — keeping it would rotate twice), pixel dimensions,
/// strip/thumbnail data, sub-IFD pointers, and the MakerNote (its internal offsets are
/// relative to the original file). Only the primary IFD chain is kept, so the embedded
/// thumbnail is not carried.
pub struct CarriedExif(little_exif::metadata::Metadata);

impl CarriedExif {
    /// `None` when the format is unsupported or carries no usable EXIF.
    // little_exif's reader takes `&Vec<u8>`; accepting it too avoids copying up to 32 MiB.
    #[allow(clippy::ptr_arg)]
    pub fn extract(bytes: &Vec<u8>) -> Option<Self> {
        use little_exif::{filetype::FileExtension, metadata::Metadata};

        let file_type = FileExtension::auto_detect(&mut Cursor::new(bytes))?;
        let source = Metadata::new_from_vec(bytes, file_type).ok()?;
        let mut kept = Metadata::new();
        for ifd in source
            .get_ifds()
            .iter()
            .filter(|ifd| ifd.get_generic_ifd_nr() == 0)
        {
            for tag in ifd.get_tags() {
                if !is_layout_tag(tag.as_u16(), ifd.get_ifd_type()) {
                    kept.set_tag(tag.clone());
                }
            }
        }
        kept.get_ifds()
            .iter()
            .any(|ifd| !ifd.get_tags().is_empty())
            .then_some(Self(kept))
    }

    /// Merges the carried tags into `jpeg`. `jpeg` is left untouched on failure.
    pub fn apply_to_jpeg(&self, jpeg: &mut Vec<u8>) -> Result<(), AppError> {
        use little_exif::{filetype::FileExtension, metadata::Metadata};

        if !is_jpeg_magic(jpeg) {
            return Err(AppError::Internal(
                "CarriedExif applied to non-JPEG bytes".into(),
            ));
        }
        let mut candidate = jpeg.clone();
        let mut merged = Metadata::new_from_vec(&candidate, FileExtension::JPEG)
            .unwrap_or_else(|_| Metadata::new());
        for ifd in self.0.get_ifds() {
            for tag in ifd.get_tags() {
                merged.set_tag(tag.clone());
            }
        }
        merged
            .write_to_vec(&mut candidate, FileExtension::JPEG)
            .map_err(|e| AppError::Internal(format!("exif write failed: {e}")))?;
        *jpeg = candidate;
        Ok(())
    }
}

/// Tags that describe the original file's layout rather than its content.
fn is_layout_tag(hex: u16, group: little_exif::ifd::ExifTagGroup) -> bool {
    use little_exif::ifd::ExifTagGroup;
    match group {
        // ImageWidth/Length, BitsPerSample, Compression, Photometric, StripOffsets,
        // Orientation, SamplesPerPixel, RowsPerStrip, StripByteCounts, PlanarConfig,
        // thumbnail offset/length, ExifOffset, GPSInfo.
        ExifTagGroup::GENERIC => matches!(
            hex,
            0x0100..=0x0103
                | 0x0106
                | 0x0111
                | 0x0112
                | 0x0115..=0x0117
                | 0x011C
                | 0x0201
                | 0x0202
                | 0x8769
                | 0x8825
        ),
        // MakerNote, PixelX/YDimension, InteropOffset.
        ExifTagGroup::EXIF => matches!(hex, 0x927C | 0xA002 | 0xA003 | 0xA005),
        _ => false,
    }
}

fn truncate_exif_text(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let end: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{end}…")
}

pub fn exif_image_description(jpeg: &[u8]) -> Option<String> {
    let mut cursor = Cursor::new(jpeg);
    let exif = exif::Reader::new()
        .continue_on_error(true)
        .read_from_container(&mut cursor)
        .ok()?;
    let field = exif.get_field(exif::Tag::ImageDescription, exif::In::PRIMARY)?;
    let s = field.display_value().to_string();
    let s = s.trim().to_string();
    (!s.is_empty()).then_some(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ExtendedColorType, ImageBuffer, ImageEncoder, Rgb};

    fn tiny_png() -> Vec<u8> {
        let img: ImageBuffer<Rgb<u8>, Vec<u8>> =
            ImageBuffer::from_fn(8, 8, |x, y| Rgb([(x * 30) as u8, (y * 30) as u8, 128]));
        let mut buf = Vec::new();
        image::codecs::png::PngEncoder::new(&mut buf)
            .write_image(img.as_raw(), 8, 8, ExtendedColorType::Rgb8)
            .unwrap();
        buf
    }

    #[test]
    fn sniffs_png_webp_and_defaults_to_jpeg() {
        let webp = [b"RIFF".as_slice(), &[0, 0, 0, 0], b"WEBPVP8 "].concat();
        assert_eq!(sniff_image_content_type(&tiny_png()), "image/png");
        assert_eq!(sniff_image_content_type(&webp), "image/webp");
        assert_eq!(
            sniff_image_content_type(&[0xFF, 0xD8, 0xFF, 0xE0]),
            "image/jpeg"
        );
        // A truncated RIFF header must not index out of bounds.
        assert_eq!(sniff_image_content_type(b"RIFF"), "image/jpeg");
        assert_eq!(sniff_image_content_type(&[]), "image/jpeg");
    }

    #[test]
    fn only_png_and_webp_preserve_alpha() {
        assert!(preserves_alpha("image/png"));
        assert!(preserves_alpha(" IMAGE/WEBP "));
        assert!(!preserves_alpha("image/jpeg"));
        assert!(!preserves_alpha("video/mp4"));
    }

    #[test]
    fn process_png_becomes_jpeg_with_thumbnail() {
        let out = process_image(tiny_png(), Some("image/png".into())).unwrap();
        assert_eq!(out.content_type, "image/jpeg");
        assert!(out.reencoded);
        assert!(is_jpeg_blob(&out.bytes, "image/jpeg"));
        assert!(!out.thumbnail_bytes.is_empty());
        assert!(is_jpeg_blob(&out.thumbnail_bytes, "image/jpeg"));
    }

    #[test]
    fn ensure_jpeg_response_passes_jpeg_through() {
        let processed = process_image(tiny_png(), Some("image/png".into())).unwrap();
        let again = ensure_jpeg_response(processed.bytes.clone(), "image/jpeg").unwrap();
        assert_eq!(again, processed.bytes);
    }

    #[test]
    fn ensure_jpeg_response_transcodes_png() {
        let png = tiny_png();
        let jpeg = ensure_jpeg_response(png, "image/png").unwrap();
        assert!(is_jpeg_blob(&jpeg, "image/jpeg"));
    }

    #[test]
    fn generated_jpeg_embeds_prompt_in_exif() {
        let prompt = "a red cube on a marble table, studio lighting";
        let out = process_generated_image(
            tiny_png(),
            Some("image/png".into()),
            prompt,
            MAX_IMAGE_EDGE,
            None,
        )
        .unwrap();
        let desc = exif_image_description(&out.bytes).unwrap();
        assert!(desc.contains("red cube"));
    }

    #[test]
    fn upload_path_does_not_embed_prompt() {
        let out = process_image(tiny_png(), Some("image/png".into())).unwrap();
        assert!(exif_image_description(&out.bytes).is_none());
    }

    /// A small JPEG carrying the given EXIF, as a camera or generator would write it.
    fn jpeg_with_exif(make: &str, description: Option<&str>) -> Vec<u8> {
        use little_exif::{exif_tag::ExifTag, filetype::FileExtension, metadata::Metadata};
        let mut jpeg = process_image(tiny_png(), None).unwrap().bytes;
        let mut metadata = Metadata::new();
        metadata.set_tag(ExifTag::Make(make.to_string()));
        metadata.set_tag(ExifTag::Orientation(vec![6]));
        if let Some(d) = description {
            metadata.set_tag(ExifTag::ImageDescription(d.to_string()));
        }
        metadata
            .write_to_vec(&mut jpeg, FileExtension::JPEG)
            .unwrap();
        jpeg
    }

    fn exif_string(bytes: &[u8], tag: exif::Tag) -> Option<String> {
        let exif = exif::Reader::new()
            .continue_on_error(true)
            .read_from_container(&mut Cursor::new(bytes))
            .ok()?;
        let field = exif.get_field(tag, exif::In::PRIMARY)?;
        Some(field.display_value().to_string())
    }

    #[test]
    fn upload_keeps_content_exif_but_not_orientation() {
        let original = jpeg_with_exif("ACME", Some("a lighthouse at dusk"));
        assert!(
            exif_orientation_int(&original).is_some(),
            "fixture must carry orientation"
        );
        let out = process_upload(original, Some("image/jpeg".into())).unwrap();
        assert!(out.reencoded);
        assert!(
            exif_string(&out.bytes, exif::Tag::Make)
                .unwrap()
                .contains("ACME")
        );
        assert!(
            exif_image_description(&out.bytes)
                .unwrap()
                .contains("a lighthouse at dusk")
        );
        assert!(
            exif_orientation_int(&out.bytes).is_none(),
            "orientation is baked into pixels"
        );
        assert_eq!(out.sha256, sha256_hex(&out.bytes));
    }

    #[test]
    fn jpeg_filename_replaces_image_extension() {
        assert_eq!(jpeg_filename("cat.png"), "cat.jpg");
        assert_eq!(jpeg_filename("Cat.PNG"), "Cat.jpg");
        assert_eq!(jpeg_filename("cat.jpeg"), "cat.jpg");
        assert_eq!(jpeg_filename("cat.jpg"), "cat.jpg");
        assert_eq!(jpeg_filename("photo.v2.webp"), "photo.v2.jpg");
        assert_eq!(jpeg_filename("noext"), "noext.jpg");
        assert_eq!(jpeg_filename("release.notes"), "release.notes.jpg");
        assert_eq!(jpeg_filename(".png"), ".png.jpg");
        assert_eq!(jpeg_filename(""), "image.jpg");
    }

    #[test]
    fn upload_without_exif_stays_clean() {
        let out = process_upload(tiny_png(), Some("image/png".into())).unwrap();
        assert!(exif_image_description(&out.bytes).is_none());
    }

    #[test]
    fn generated_output_inherits_source_exif_and_its_description() {
        let source = jpeg_with_exif("ACME", Some("a lighthouse at dusk"));
        let out = process_generated_image(
            tiny_png(),
            Some("image/png".into()),
            "img-utils.depth",
            MAX_IMAGE_EDGE,
            Some(&source),
        )
        .unwrap();
        assert!(
            exif_string(&out.bytes, exif::Tag::Make)
                .unwrap()
                .contains("ACME")
        );
        // The original's description wins over the tool's name.
        assert!(
            exif_image_description(&out.bytes)
                .unwrap()
                .contains("a lighthouse at dusk")
        );
        assert!(exif_orientation_int(&out.bytes).is_none());
        assert_eq!(out.sha256, sha256_hex(&out.bytes));
    }

    #[test]
    fn generated_output_falls_back_to_prompt_when_source_has_no_description() {
        let source = jpeg_with_exif("ACME", None);
        let out = process_generated_image(
            tiny_png(),
            Some("image/png".into()),
            "img-utils.depth",
            MAX_IMAGE_EDGE,
            Some(&source),
        )
        .unwrap();
        assert!(
            exif_string(&out.bytes, exif::Tag::Make)
                .unwrap()
                .contains("ACME")
        );
        assert!(
            exif_image_description(&out.bytes)
                .unwrap()
                .contains("img-utils.depth")
        );
    }

    fn wide_jpeg(width: u32, height: u32) -> Vec<u8> {
        let img: ImageBuffer<Rgb<u8>, Vec<u8>> =
            ImageBuffer::from_fn(width, height, |x, _| Rgb([(x % 256) as u8, 64, 192]));
        let mut buf = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut Cursor::new(&mut buf))
            .write_image(img.as_raw(), width, height, ExtendedColorType::Rgb8)
            .unwrap();
        buf
    }

    #[test]
    fn oversized_jpeg_bypasses_transcoding() {
        // Any dimension > 6000 → original bytes are stored verbatim, never re-encoded.
        let jpeg = wide_jpeg(6001, 4);
        let out = process_image(jpeg.clone(), Some("image/jpeg".into())).unwrap();
        assert!(!out.reencoded);
        assert!(!out.rescaled);
        assert_eq!(out.bytes, jpeg, "bytes must pass through unmodified");
        assert_eq!(out.content_type, "image/jpeg");
        assert_eq!(out.width, 6001);
        assert_eq!(out.height, 4);
        // Thumbnail is still produced (shrink-on-load) and fits the thumbnail box.
        assert!(is_jpeg_blob(&out.thumbnail_bytes, "image/jpeg"));
        let thumb = image::load_from_memory(&out.thumbnail_bytes).unwrap();
        assert!(thumb.width().max(thumb.height()) <= THUMBNAIL_MAX_EDGE);
    }

    #[test]
    fn normal_jpeg_is_still_transcoded() {
        // Small JPEG under both thresholds → normal decode + re-encode path.
        let jpeg = wide_jpeg(64, 64);
        let out = process_image(jpeg, Some("image/jpeg".into())).unwrap();
        assert!(out.reencoded);
    }
}

//! Local, in-memory subscription QR conversion. Errors carry no payload or path.
use std::{
    fs::File,
    io::{Cursor, Read},
    path::Path,
};

use image::{ImageError, ImageFormat, ImageReader, Limits};
use qrcode::{Color, QrCode};
use url::Url;
use verve_core::parse_deep_link_import_url;

const MAX_FILE: u64 = 8 * 1024 * 1024;
const MAX_SIDE: u32 = 4096;
const MAX_PAYLOAD: usize = 2048;

/// A verified candidate. Keep the raw payload private until import is confirmed.
pub struct Subscription {
    /// Original HTTP(S) URL or supported install-config deep link.
    pub raw: String,
    /// Target origin without credentials, path, query or fragment.
    pub origin: String,
}

/// Square QR image before adding a quiet zone of at least four modules.
pub struct Matrix {
    /// Number of modules along one edge.
    pub width: usize,
    /// Row-major modules, with true indicating black.
    pub dark: Vec<bool>,
}

/// Displayable failure categories. No input-derived diagnostic strings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QrError {
    /// Inaccessible, non-local, malformed or unsupported image.
    Image,
    /// File, image dimensions or QR payload exceed the allowed budget.
    TooLarge,
    /// No QR code found.
    Missing,
    /// Multiple candidates would make the user's selection ambiguous.
    Multiple,
    /// Unreadable QR code or unsupported subscription.
    Invalid,
}

fn origin(raw: &str) -> Result<String, QrError> {
    if raw.len() > MAX_PAYLOAD {
        return Err(QrError::TooLarge);
    }
    let (scheme, rest) = raw.split_once("://").ok_or(QrError::Invalid)?;
    if !scheme.eq_ignore_ascii_case("https") && !scheme.eq_ignore_ascii_case("http") {
        return Err(QrError::Invalid);
    }
    if rest.starts_with(['/', '?', '#'])
        || raw.contains('\\')
        || raw.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(QrError::Invalid);
    }
    let url = Url::parse(raw).map_err(|_| QrError::Invalid)?;
    if !url.has_host() {
        return Err(QrError::Invalid);
    }
    Ok(url.origin().ascii_serialization())
}

fn subscription(raw: String) -> Result<Subscription, QrError> {
    if raw.len() > MAX_PAYLOAD {
        return Err(QrError::TooLarge);
    }
    let origin = match parse_deep_link_import_url(&raw) {
        Ok(request) => origin(&request.url)?,
        Err(_) => origin(&raw)?,
    };
    Ok(Subscription { raw, origin })
}

/// Encode a remote subscription locally, without any filesystem or network access.
pub fn encode(url: &str) -> Result<Matrix, QrError> {
    origin(url)?;
    let code = QrCode::new(url.as_bytes()).map_err(|_| QrError::TooLarge)?;
    Ok(Matrix {
        width: code.width(),
        dark: code
            .into_colors()
            .into_iter()
            .map(|color| color == Color::Dark)
            .collect(),
    })
}

#[cfg(windows)]
fn local(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    use windows_sys::Win32::{
        Storage::FileSystem::GetDriveTypeW,
        System::WindowsProgramming::{DRIVE_CDROM, DRIVE_FIXED, DRIVE_RAMDISK, DRIVE_REMOVABLE},
    };

    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return false;
    };
    let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = prefix.kind() else {
        return false;
    };
    let root = [u16::from(letter), b':' as u16, b'\\' as u16, 0];
    // SAFETY: root is a live NUL-terminated drive root.
    let drive = unsafe { GetDriveTypeW(root.as_ptr()) };
    path.is_absolute()
        && matches!(
            drive,
            DRIVE_FIXED | DRIVE_RAMDISK | DRIVE_REMOVABLE | DRIVE_CDROM
        )
}

#[cfg(not(windows))]
fn local(path: &Path) -> bool {
    path.is_absolute() && !path.as_os_str().as_encoded_bytes().starts_with(b"//")
}

fn read_local(path: &Path) -> Result<Vec<u8>, QrError> {
    if !local(path) {
        return Err(QrError::Image);
    }
    let path = path.canonicalize().map_err(|_| QrError::Image)?;
    if !local(&path) || !path.is_file() {
        return Err(QrError::Image);
    }
    let file = File::open(path).map_err(|_| QrError::Image)?;
    let mut bytes = Vec::new();
    file.take(MAX_FILE + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| QrError::Image)?;
    if bytes.len() as u64 > MAX_FILE {
        return Err(QrError::TooLarge);
    }
    Ok(bytes)
}

/// Inspect a selected local PNG or JPEG. This blocking function runs off the UI thread.
pub fn decode(path: &Path) -> Result<Subscription, QrError> {
    let bytes = read_local(path)?;
    let format = image::guess_format(&bytes).map_err(|_| QrError::Image)?;
    if !matches!(format, ImageFormat::Png | ImageFormat::Jpeg) {
        return Err(QrError::Image);
    }
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(96 * 1024 * 1024);
    reader.limits(limits);
    let image = reader.decode().map_err(|err| match err {
        ImageError::Limits(_) => QrError::TooLarge,
        _ => QrError::Image,
    })?;
    let mut prepared = rqrr::PreparedImage::prepare(image.into_luma8());
    let grids = prepared.detect_grids();
    match grids.as_slice() {
        [] => Err(QrError::Missing),
        [grid] => {
            let (_, raw) = grid.decode().map_err(|_| QrError::Invalid)?;
            subscription(raw)
        }
        _ => Err(QrError::Multiple),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{GrayImage, Luma};

    fn render(matrix: &Matrix) -> GrayImage {
        let side = (matrix.width as u32 + 8) * 5;
        GrayImage::from_fn(side, side, |x, y| {
            let x = (x / 5) as usize;
            let y = (y / 5) as usize;
            let inner = 4..matrix.width + 4;
            let dark = inner.contains(&x)
                && inner.contains(&y)
                && matrix.dark[(y - 4) * matrix.width + x - 4];
            Luma([if dark { 0 } else { 255 }])
        })
    }

    fn inspect(image: &GrayImage, format: ImageFormat) -> Result<Subscription, QrError> {
        let file = tempfile::NamedTempFile::new().unwrap();
        image.save_with_format(file.path(), format).unwrap();
        decode(file.path())
    }

    #[test]
    fn local_images_round_trip_and_preview_only_target_origin() {
        let raw = "https://user:pass@example.org:8443/sub/path-token?q=secret#fragment";
        let image = render(&encode(raw).unwrap());
        for format in [ImageFormat::Png, ImageFormat::Jpeg] {
            let found = inspect(&image, format).unwrap();
            assert_eq!(found.origin, "https://example.org:8443");
            assert_eq!(found.raw, raw);
        }
        let deep = "clash://install-config?url=https%3A%2F%2Fexample.org%2Fsecret&name=Work";
        let found = subscription(deep.to_owned()).unwrap();
        assert_eq!(found.raw, deep);
        assert_eq!(found.origin, "https://example.org");
        assert_eq!(encode(deep).err(), Some(QrError::Invalid));
    }

    #[test]
    fn payload_limits_and_invalid_schemes() {
        let mut raw = String::from("https://example.org/");
        raw.push_str(&"x".repeat(MAX_PAYLOAD - raw.len()));
        let image = render(&encode(&raw).unwrap());
        assert_eq!(inspect(&image, ImageFormat::Png).unwrap().raw, raw);
        raw.push('x');
        assert_eq!(encode(&raw).err(), Some(QrError::TooLarge));
        assert_eq!(subscription(raw).err(), Some(QrError::TooLarge));
        for value in [
            "",
            "file:///C:/secret",
            "javascript:alert(1)",
            "https:///secret",
            "https://",
            "http://host/a\nb",
            "https://example.org:notaport",
            "https://domain/a b",
            "verve://install-config?url=file:///secret",
            "https:example.org/foo://bar",
        ] {
            assert_eq!(subscription(value.into()).err(), Some(QrError::Invalid));
        }
    }

    #[test]
    fn missing_and_ambiguous_codes_are_distinct() {
        let qr = render(&encode("https://example.org").unwrap());
        let mut image = GrayImage::from_pixel(qr.width() * 2, qr.height(), Luma([255]));
        assert_eq!(
            inspect(&image, ImageFormat::Png).err(),
            Some(QrError::Missing)
        );
        image::imageops::replace(&mut image, &qr, 0, 0);
        image::imageops::replace(&mut image, &qr, i64::from(qr.width()), 0);
        assert_eq!(
            inspect(&image, ImageFormat::Png).err(),
            Some(QrError::Multiple)
        );
    }

    #[test]
    fn rejects_network_paths_non_images_and_oversized_images() {
        assert!(!local(Path::new(r"\\server\share\image.png")));
        assert!(!local(Path::new("//server/share/image.png")));
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), b"not an image").unwrap();
        assert_eq!(decode(file.path()).err(), Some(QrError::Image));
        file.as_file().set_len(MAX_FILE + 1).unwrap();
        assert_eq!(decode(file.path()).err(), Some(QrError::TooLarge));
        let wide = GrayImage::new(MAX_SIDE + 1, 1);
        assert_eq!(
            inspect(&wide, ImageFormat::Png).err(),
            Some(QrError::TooLarge)
        );
    }
}

//! Local operating-system OCR for a bounded, caller-supplied pixel frame.
//! No file access, remote analysis, model download or inferred confidence.

/// Upper bound on both input dimensions, independent of the OS limit.
pub const MAX_SIDE: u32 = 2048;

#[derive(Clone, Debug, PartialEq)]
pub struct Word {
    pub text: String,
    /// X, Y, width, height in input-frame pixels.
    pub bounds: [f32; 4],
}

#[derive(Clone, Debug, PartialEq)]
pub struct Recognition {
    pub language: String,
    pub text: String,
    pub words: Vec<Word>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Unavailable,
    MissingLanguage,
    InvalidImage,
    RecognitionFailed,
}

/// Installed OCR recognizer language tags. Call this on a background thread.
pub fn available_languages() -> Result<Vec<String>, Error> {
    platform::available_languages()
}

/// Recognize straight-alpha RGBA pixels with the chosen installed language.
/// Call this blocking function on a dedicated background thread. There is no
/// automatic language fallback. Transparent pixels are composited onto white.
pub fn recognize_rgba(
    width: u32,
    height: u32,
    rgba: &[u8],
    language: &str,
) -> Result<Recognition, Error> {
    if width == 0
        || height == 0
        || width > MAX_SIDE
        || height > MAX_SIDE
        || rgba.len() != width as usize * height as usize * 4
    {
        return Err(Error::InvalidImage);
    }
    platform::recognize_rgba(width, height, rgba, language)
}

#[cfg(windows)]
mod platform {
    use super::*;
    use windows::{
        Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap},
        Media::Ocr::OcrEngine,
        Storage::Streams::DataWriter,
        Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize},
    };

    struct Apartment;

    impl Apartment {
        fn new() -> Result<Self, Error> {
            // A successful WinRT initialization must be balanced on this thread.
            unsafe { RoInitialize(RO_INIT_MULTITHREADED) }
                .map_err(|_| Error::Unavailable)?;
            Ok(Self)
        }
    }

    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { RoUninitialize() };
        }
    }

    thread_local! {
        static OCR_APARTMENT: Result<Apartment, Error> = Apartment::new();
    }

    fn ensure_apartment() -> Result<(), Error> {
        OCR_APARTMENT.with(|apartment| apartment.as_ref().map(|_| ()).map_err(|error| *error))
    }

    pub(super) fn available_languages() -> Result<Vec<String>, Error> {
        ensure_apartment()?;
        let languages = OcrEngine::AvailableRecognizerLanguages()
            .map_err(|_| Error::Unavailable)?;
        let mut tags = Vec::new();
        for index in 0..languages.Size().map_err(|_| Error::Unavailable)? {
            tags.push(
                languages.GetAt(index).map_err(|_| Error::Unavailable)?
                    .LanguageTag().map_err(|_| Error::Unavailable)?
                    .to_string(),
            );
        }
        tags.sort();
        tags.dedup();
        Ok(tags)
    }

    pub(super) fn recognize_rgba(
        width: u32,
        height: u32,
        rgba: &[u8],
        language: &str,
    ) -> Result<Recognition, Error> {
        ensure_apartment()?;
        let languages = OcrEngine::AvailableRecognizerLanguages().map_err(|_| Error::Unavailable)?;
        let mut selected = None;
        for index in 0..languages.Size().map_err(|_| Error::Unavailable)? {
            let installed = languages.GetAt(index).map_err(|_| Error::Unavailable)?;
            let tag = installed.LanguageTag().map_err(|_| Error::Unavailable)?.to_string();
            if tag.eq_ignore_ascii_case(language) {
                selected = Some(installed);
                break;
            }
        }
        let language = selected.ok_or(Error::MissingLanguage)?;
        let engine = OcrEngine::TryCreateFromLanguage(&language)
            .map_err(|_| Error::Unavailable)?;
        let limit = OcrEngine::MaxImageDimension().map_err(|_| Error::Unavailable)?;
        if width > limit || height > limit {
            return Err(Error::InvalidImage);
        }

        // Use BGRA8 with opaque alpha, retaining color and avoiding Gray8 row padding.
        let mut bgra = Vec::with_capacity(rgba.len());
        for pixel in rgba.chunks_exact(4) {
            let alpha = u32::from(pixel[3]);
            let opaque = |channel: u8| {
                ((u32::from(channel) * alpha + 255 * (255 - alpha) + 127) / 255) as u8
            };
            bgra.extend_from_slice(&[opaque(pixel[2]), opaque(pixel[1]), opaque(pixel[0]), 255]);
        }
        let failed = |_| Error::RecognitionFailed;
        let writer = DataWriter::new().map_err(failed)?;
        writer.WriteBytes(&bgra).map_err(failed)?;
        let buffer = writer.DetachBuffer().map_err(failed)?;
        let image = SoftwareBitmap::CreateCopyFromBuffer(
            &buffer,
            BitmapPixelFormat::Bgra8,
            width as i32,
            height as i32,
        ).map_err(failed)?;
        let output = engine.RecognizeAsync(&image).map_err(failed)?
            .join().map_err(failed)?;
        let recognized_language = engine.RecognizerLanguage().map_err(failed)?
            .LanguageTag().map_err(failed)?.to_string();
        let lines = output.Lines().map_err(failed)?;
        let mut words = Vec::new();
        for index in 0..lines.Size().map_err(failed)? {
            let line = lines.GetAt(index).map_err(failed)?;
            let line_words = line.Words().map_err(failed)?;
            for index in 0..line_words.Size().map_err(failed)? {
                let word = line_words.GetAt(index).map_err(failed)?;
                let bounds = word.BoundingRect().map_err(failed)?;
                words.push(Word {
                    text: word.Text().map_err(failed)?.to_string(),
                    bounds: [bounds.X, bounds.Y, bounds.Width, bounds.Height],
                });
            }
        }
        Ok(Recognition {
            language: recognized_language,
            text: output.Text().map_err(failed)?.to_string(),
            words,
        })
    }
}

#[cfg(not(windows))]
mod platform {
    use super::*;

    pub(super) fn available_languages() -> Result<Vec<String>, Error> {
        Err(Error::Unavailable)
    }

    pub(super) fn recognize_rgba(
        _width: u32,
        _height: u32,
        _rgba: &[u8],
        _language: &str,
    ) -> Result<Recognition, Error> {
        Err(Error::Unavailable)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_bad_images_before_platform_call() {
        assert_eq!(recognize_rgba(0, 1, &[], "en-US"), Err(Error::InvalidImage));
        assert_eq!(recognize_rgba(MAX_SIDE + 1, 1, &[], "en-US"), Err(Error::InvalidImage));
        assert_eq!(recognize_rgba(1, 1, &[0; 3], "en-US"), Err(Error::InvalidImage));
    }

    #[cfg(not(windows))]
    #[test]
    fn non_windows_is_explicitly_unavailable() {
        assert_eq!(available_languages(), Err(Error::Unavailable));
        assert_eq!(recognize_rgba(1, 1, &[0; 4], "en-US"), Err(Error::Unavailable));
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires the installed Windows OCR zh-Hans-CN language"]
    fn real_windows_ocr_recognizes_clear_chinese_and_latin() {
        let style = concat_text::TitleStyle {
            content: "中文字幕 TEST 123".into(),
            font_family: "Noto Sans CJK SC".into(),
            font_size: 0.22,
            font_weight: 700.0,
            italic: false,
            underline: false,
            strikethrough: false,
            color: "#000000".into(),
            align: concat_text::Align::Center,
            stroke_width: 0.0,
            stroke_color: "#000000".into(),
            shadow: false,
            background: String::new(),
            background_radius: 0.0,
            background_padding_x: 0.0,
            background_padding_y: 0.0,
            line_height: 1.2,
            tracking: 0.0,
            max_width: 0.0,
            max_height: 0.0,
            runs: Vec::new(),
        };
        let frame = concat_text::render_frame(&concat_text::Fonts::new(), &style, 900, 250).unwrap();
        assert!(available_languages().unwrap().contains(&"zh-Hans-CN".to_string()));
        let result = recognize_rgba(frame.width, frame.height, &frame.rgba, "zh-Hans-CN").unwrap();
        let text: String = result.text.chars().filter(|c| !c.is_whitespace()).collect();
        assert_eq!(result.language, "zh-Hans-CN");
        assert!(text.contains("中文字幕") && text.contains("TEST") && text.contains("123"), "{text}");
        assert!(!result.words.is_empty());
        for word in result.words {
            let [x, y, w, h] = word.bounds;
            assert!(x >= 0.0 && y >= 0.0 && w > 0.0 && h > 0.0);
            assert!(x + w <= frame.width as f32 && y + h <= frame.height as f32);
        }
        assert_eq!(recognize_rgba(1, 1, &[255; 4], "zz-ZZ"), Err(Error::MissingLanguage));
    }
}

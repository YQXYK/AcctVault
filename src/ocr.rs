use anyhow::{bail, Result};
use image::RgbaImage;
use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::{OcrEngine, OcrLine, OcrWord};
use windows::Storage::Streams::DataWriter;
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};

const MAX_DIMENSION: u32 = 4096;

#[derive(Debug, Clone)]
pub struct Line {
    pub text: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Line {
    pub fn center_y(&self) -> f32 {
        self.y + self.h * 0.5
    }

    pub fn center_x(&self) -> f32 {
        self.x + self.w * 0.5
    }
}

pub fn recognize(image: &RgbaImage) -> Result<String> {
    Ok(recognize_lines(image)?
        .into_iter()
        .map(|line| line.text)
        .collect::<Vec<_>>()
        .join("\n"))
}

pub fn recognize_lines(image: &RgbaImage) -> Result<Vec<Line>> {
    let (width, height) = (image.width(), image.height());
    if width == 0 || height == 0 {
        bail!("empty image");
    }
    let max = MAX_DIMENSION.min(OcrEngine::MaxImageDimension().unwrap_or(MAX_DIMENSION).max(320));
    let (width, height) = fit_dimensions(width, height, max);

    let source = if width == image.width() && height == image.height() {
        image.clone()
    } else {
        image::imageops::resize(
            image,
            width,
            height,
            image::imageops::FilterType::Lanczos3,
        )
    };

    let mut bgra = source.as_raw().clone();
    for pixel in bgra.chunks_exact_mut(4) {
        pixel.swap(0, 2);
        pixel[3] = 255;
    }

    unsafe {
        let _ = RoInitialize(RO_INIT_MULTITHREADED);
    }

    let engine = create_engine()?;

    let writer = DataWriter::new()?;
    writer.WriteBytes(&bgra)?;
    let buffer = writer.DetachBuffer()?;
    let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
        &buffer,
        BitmapPixelFormat::Bgra8,
        width as i32,
        height as i32,
    )?;

    let result = engine.RecognizeAsync(&bitmap)?.get()?;
    let lines = result.Lines()?;
    let mut out = Vec::new();
    for line in &lines {
        if let Some(text) = text_of_line(&line) {
            out.push(text);
        }
    }
    let scale_x = image.width() as f32 / width as f32;
    let scale_y = image.height() as f32 / height as f32;
    for line in &mut out {
        line.x *= scale_x;
        line.w *= scale_x;
        line.y *= scale_y;
        line.h *= scale_y;
    }
    merge_columns(out, image.width() as f32, image.height() as f32)
}

fn fit_dimensions(width: u32, height: u32, max: u32) -> (u32, u32) {
    if width <= max && height <= max {
        return (width, height);
    }
    let scale = max as f32 / width.max(height) as f32;
    (
        ((width as f32 * scale).round() as u32).max(1),
        ((height as f32 * scale).round() as u32).max(1),
    )
}

fn create_engine() -> Result<OcrEngine> {
    for tag in ["zh-Hans-CN", "zh-Hans", "zh-CN", "zh-Hant", "ja-JP", "en-US"] {
        let language = windows::core::HSTRING::from(tag);
        if let Ok(lang) = Language::CreateLanguage(&language) {
            if let Ok(engine) = OcrEngine::TryCreateFromLanguage(&lang) {
                return Ok(engine);
            }
        }
    }
    Ok(OcrEngine::TryCreateFromUserProfileLanguages()?)
}

fn text_of_line(line: &OcrLine) -> Option<Line> {
    let words = line.Words().ok()?;
    let mut entries: Vec<(OcrWord, f32, f32, f32, f32)> = Vec::new();
    for word in &words {
        match word.BoundingRect() {
            Ok(rect) => entries.push((word, rect.X, rect.Y, rect.Width, rect.Height)),
            Err(_) => entries.push((word, 0.0, 0.0, 0.0, 0.0)),
        }
    }
    if entries.is_empty() {
        let text = line.Text().ok()?.to_string().trim().to_string();
        if text.is_empty() {
            return None;
        }
        return Some(Line {
            text,
            x: 0.0,
            y: 0.0,
            w: 0.0,
            h: 0.0,
        });
    }
    let mut min_x = f32::MAX;
    let mut min_y = f32::MAX;
    let mut max_x = f32::MIN;
    let mut max_y = f32::MIN;
    for (_, x, y, w, h) in &entries {
        min_x = min_x.min(*x);
        min_y = min_y.min(*y);
        max_x = max_x.max(x + w);
        max_y = max_y.max(y + h);
    }
    let line_height = entries
        .iter()
        .map(|(_, _, _, _, h)| *h)
        .fold(0.0f32, f32::max);
    let mut prev_right: Option<f32> = None;
    let mut text = String::new();
    for (word, x, _, w, _) in &entries {
        let word_text = word.Text().map(|s| s.to_string()).unwrap_or_default();
        if word_text.is_empty() {
            continue;
        }
        if let Some(prev) = prev_right {
            let gap = x - prev;
            if !text.is_empty()
                && gap > (line_height * 0.45).max(2.0)
                && needs_space(&text, &word_text)
            {
                text.push(' ');
            }
        }
        text.push_str(&word_text);
        prev_right = Some(x + w);
    }
    let text = text.trim().to_string();
    if text.is_empty() {
        return None;
    }
    Some(Line {
        text,
        x: min_x,
        y: min_y,
        w: max_x - min_x,
        h: max_y - min_y,
    })
}

fn needs_space(prev: &str, next: &str) -> bool {
    let prev_char = prev.chars().last();
    let next_char = next.chars().next();
    match (prev_char, next_char) {
        (Some(a), Some(b)) => {
            let ascii_a = a.is_ascii_alphanumeric();
            let ascii_b = b.is_ascii_alphanumeric();
            ascii_a && ascii_b
        }
        _ => false,
    }
}

/// Two-column layouts ("label value") get flattened into "label: value",
/// and lines that sit on the same visual row get merged left-to-right.
fn merge_columns(mut lines: Vec<Line>, image_w: f32, image_h: f32) -> Result<Vec<Line>> {
    if lines.is_empty() {
        return Ok(lines);
    }
    lines.retain(|line| !line.text.trim().is_empty());
    for line in &mut lines {
        if line.h <= 0.0 {
            line.h = (image_h * 0.02).clamp(8.0, 64.0);
        }
    }
    let heights: Vec<f32> = lines.iter().map(|line| line.h).collect();
    let median_h = median(&heights);
    lines.sort_by(|a, b| {
        a.center_y()
            .partial_cmp(&b.center_y())
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let mut rows: Vec<Vec<Line>> = Vec::new();
    for line in lines {
        if let Some(row) = rows.last_mut() {
            let row_cy = row.iter().map(Line::center_y).sum::<f32>() / row.len() as f32;
            if (line.center_y() - row_cy).abs() <= median_h.max(8.0) * 0.6 {
                row.push(line);
                continue;
            }
        }
        rows.push(vec![line]);
    }

    let mut out = Vec::new();
    for mut row in rows {
        row.sort_by(|a, b| {
            a.x.partial_cmp(&b.x)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let starts_far_left = row.first().map(|l| l.x < image_w * 0.12).unwrap_or(false);
        let has_gap = row.len() >= 2 && {
            let first_right = row[0].x + row[0].w;
            row[1].x - first_right > image_w * 0.06
        };
        if row.len() == 2 && starts_far_left && has_gap && looks_like_label(&row[0].text) {
            let label = clean_label(&row[0].text);
            let value = row[1].text.trim();
            out.push(Line {
                text: format!("{label}: {value}"),
                x: row[0].x,
                y: row[0].y,
                w: row[1].x + row[1].w - row[0].x,
                h: row[0].h.max(row[1].h),
            });
            continue;
        }
        let mut text = String::new();
        for line in &row {
            let part = line.text.trim();
            if part.is_empty() {
                continue;
            }
            if !text.is_empty() && needs_space(&text, part) {
                text.push(' ');
            }
            text.push_str(part);
        }
        let first = &row[0];
        let last = row.last().unwrap();
        out.push(Line {
            text,
            x: first.x,
            y: first.y,
            w: last.x + last.w - first.x,
            h: first.h.max(last.h),
        });
    }
    Ok(out)
}

fn median(values: &[f32]) -> f32 {
    if values.is_empty() {
        return 12.0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    sorted[sorted.len() / 2]
}

fn looks_like_label(text: &str) -> bool {
    let text = clean_label(text);
    if text.is_empty() {
        return false;
    }
    let compact = text.chars().all(|c| !c.is_whitespace());
    if text.chars().count() > 16 {
        return false;
    }
    if compact && text.chars().count() <= 4 && text.chars().any(is_cjk) {
        return true;
    }
    let lower = text.to_ascii_lowercase();
   LBL_NEW.iter().any(|candidate| *candidate == lower)
       || (compact && text.chars().count() <= 6 && text.chars().all(|c| c.is_ascii_alphabetic()))
}

const LBL_NEW: &[&str] = &[
    "account",
    "username",
    "user name",
    "user",
    "login",
    "email",
    "e-mail",
    "mail",
    "password",
    "passwd",
    "pwd",
    "pass",
    "site",
    "platform",
    "website",
    "web",
    "url",
    "link",
    "note",
    "notes",
    "remark",
    "memo",
    "phone",
    "mobile",
    "number",
    "token",
    "secret",
    "key",
    "apikey",
    "api key",
    "id",
    "pin",
    "code",
    "server",
    "host",
    "port",
];

fn clean_label(text: &str) -> String {
    text.trim()
        .trim_end_matches(|c: char| matches!(c, ':' | '：' | '=' | '|' | '｜'))
        .trim()
        .to_string()
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x3040..=0x30FF
        | 0xAC00..=0xD7AF)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fits_large_images() {
        assert_eq!(fit_dimensions(2000, 1000, 4096), (2000, 1000));
        let (w, h) = fit_dimensions(8000, 4000, 4096);
        assert!(w <= 4096 && h <= 4096);
        assert!((w as f32 / h as f32 - 2.0).abs() < 0.01);
    }

    #[test]
    fn cjk_runs_have_no_spaces() {
        assert!(!needs_space("密", "码"));
        assert!(needs_space("abc", "def"));
        assert!(!needs_space("abc", "中"));
    }
}

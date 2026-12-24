//! Words of scanned pages, read with the text recognition built into Windows.
//! Nothing leaves the computer.
use crate::Result;

/// A word and its place on the page, from the top left corner.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Word {
    pub text: String,
    pub left: f64,
    pub top: f64,
    pub width: f64,
    pub height: f64,
}

impl Word {
    fn right(&self) -> f64 {
        self.left + self.width
    }
    fn middle(&self) -> f64 {
        self.top + self.height / 2.0
    }
}

fn may_be_numeric(text: &str) -> bool {
    text.chars().all(|c| {
        c.is_ascii_digit() || matches!(c, ',' | '.' | '/' | '-' | 'O' | 'o' | 'l' | 'I' | '|')
    })
}

/// Digits with their marks, also when some were taken for letters.
pub(crate) fn is_numeric(text: &str) -> bool {
    text.chars().any(|c| c.is_ascii_digit()) && may_be_numeric(text)
}

/// The usual height of a word.
pub(crate) fn usual_height(words: &[Word]) -> f64 {
    let mut heights: Vec<f64> = words.iter().map(|word| word.height).collect();
    heights.sort_by(f64::total_cmp);
    heights.get(heights.len() / 2).copied().unwrap_or(0.0)
}

/// Turn a page scanned at a slant, so that most words stand in level lines.
fn straighten(words: &mut [Word]) {
    let bin = 0.3 * usual_height(words);
    if bin <= 0.0 {
        return;
    }
    let turned = |word: &Word, angle: f64| {
        let (x, y) = (word.left + word.width / 2.0, word.middle());
        let (sin, cos) = (-angle.to_radians()).sin_cos();
        (x * cos - y * sin, x * sin + y * cos)
    };
    let level = |angle: f64| {
        let mut bins = std::collections::HashMap::<i64, f64>::new();
        for word in &*words {
            let at = turned(word, angle).1 / bin;
            let part = at - at.floor();
            *bins.entry(at.floor() as i64).or_default() += 1.0 - part;
            *bins.entry(at.floor() as i64 + 1).or_default() += part;
        }
        bins.values().map(|count| count * count).sum::<f64>()
    };
    // From level outwards, so that a level page stays as it is.
    let (mut best, mut most) = (0.0, level(0.0) * 1.001);
    for step in 1..=100 {
        for angle in [f64::from(step) * 0.05, f64::from(step) * -0.05] {
            let score = level(angle);
            if score > most {
                (best, most) = (angle, score);
            }
        }
    }
    if best != 0.0 {
        for word in words {
            let (x, y) = turned(word, best);
            word.left = x - word.width / 2.0;
            word.top = y - word.height / 2.0;
        }
    }
}

/// A picture in shades of grey.
#[cfg_attr(not(windows), allow(dead_code))]
struct Picture {
    width: usize,
    height: usize,
    grey: Vec<u8>,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl Picture {
    /// The shade that best parts the ink from the paper.
    fn ink(&self) -> u8 {
        let mut counts = [0_u64; 256];
        for shade in &self.grey {
            counts[usize::from(*shade)] += 1;
        }
        let all = self.grey.len() as f64;
        let sum: f64 = (0_u32..)
            .zip(counts)
            .map(|(s, n)| f64::from(s) * n as f64)
            .sum();
        let (mut dark, mut dark_sum, mut best, mut most) = (0.0, 0.0, 128, 0.0);
        for (shade, count) in (0_u8..=255).zip(counts) {
            dark += count as f64;
            dark_sum += f64::from(shade) * count as f64;
            if dark == 0.0 || dark == all {
                continue;
            }
            let apart = dark_sum / dark - (sum - dark_sum) / (all - dark);
            let score = dark * (all - dark) * apart * apart;
            if score > most {
                (best, most) = (shade, score);
            }
        }
        best
    }

    /// Made larger or smaller, and turned back by an angle in degrees that
    /// its text runs clockwise.
    fn changed(&self, scale: f64, angle: f64) -> Self {
        let size = |length: usize| ((length as f64 * scale) as usize).max(1);
        let (width, height) = (size(self.width), size(self.height));
        let (sin, cos) = angle.to_radians().sin_cos();
        let (across, down) = (self.width as f64 / 2.0, self.height as f64 / 2.0);
        let shade = |x: usize, y: usize| {
            let (x, y) = (x.min(self.width - 1), y.min(self.height - 1));
            f64::from(self.grey[y * self.width + x])
        };
        let mut grey = Vec::with_capacity(width * height);
        for y in 0..height {
            for x in 0..width {
                let (x, y) = (x as f64 / scale - across, y as f64 / scale - down);
                let from = (
                    (x * cos - y * sin + across).max(0.0),
                    (x * sin + y * cos + down).max(0.0),
                );
                let (left, top) = (from.0 as usize, from.1 as usize);
                let (part, low) = (from.0.fract(), from.1.fract());
                let upper = shade(left, top) * (1.0 - part) + shade(left + 1, top) * part;
                let lower = shade(left, top + 1) * (1.0 - part) + shade(left + 1, top + 1) * part;
                grey.push((upper * (1.0 - low) + lower * low) as u8);
            }
        }
        Self {
            width,
            height,
            grey,
        }
    }

    /// Take the commas out, and give their middles. Text recognition drops
    /// amounts grouped the Indian way, such as 1,50,080.69, but not 150080.69.
    fn without_commas(&mut self, letter: f64) -> Vec<(f64, f64)> {
        let ink = self.ink();
        let paper = {
            let light: Vec<u64> = self
                .grey
                .iter()
                .filter(|s| **s > ink)
                .map(|s| u64::from(*s))
                .collect();
            (light.iter().sum::<u64>() / (light.len() as u64).max(1)) as u8
        };
        let mut seen = vec![false; self.grey.len()];
        let mut found = Vec::new();
        for start in 0..self.grey.len() {
            if seen[start] || self.grey[start] > ink {
                continue;
            }
            seen[start] = true;
            let mut spot = vec![start];
            let mut next = 0;
            let (mut left, mut right, mut top, mut bottom) = (usize::MAX, 0, usize::MAX, 0);
            while let Some(&at) = spot.get(next) {
                next += 1;
                let (x, y) = (at % self.width, at / self.width);
                (left, right) = (left.min(x), right.max(x));
                (top, bottom) = (top.min(y), bottom.max(y));
                for ny in y.saturating_sub(1)..(y + 2).min(self.height) {
                    for nx in x.saturating_sub(1)..(x + 2).min(self.width) {
                        let near = ny * self.width + nx;
                        if !seen[near] && self.grey[near] <= ink {
                            seen[near] = true;
                            spot.push(near);
                        }
                    }
                }
            }
            let (wide, high) = ((right - left + 1) as f64, (bottom - top + 1) as f64);
            // A point is lower than a comma, and as wide as it is high.
            if high < 0.2 * letter
                || high > 0.6 * letter
                || wide > 0.45 * letter
                || high < 1.25 * wide
            {
                continue;
            }
            found.push(((left + right) as f64 / 2.0, (top + bottom) as f64 / 2.0));
            // With the soft edge around it.
            for y in top.saturating_sub(2)..(bottom + 3).min(self.height) {
                for x in left.saturating_sub(2)..(right + 3).min(self.width) {
                    self.grey[y * self.width + x] = paper;
                }
            }
        }
        found
    }
}

/// The numbers of a second reading without commas in place of those that the
/// first reading has only in part or not at all.
#[cfg_attr(not(windows), allow(dead_code))]
fn combine(mut words: Vec<Word>, second: Vec<Word>, commas: &[(f64, f64)]) -> Vec<Word> {
    let height = usual_height(&words);
    let level = |a: &Word, b: &Word| (a.middle() - b.middle()).abs() < 0.5 * height;
    let mut parts: Vec<Word> = second.into_iter().filter(|w| is_numeric(&w.text)).collect();
    parts.sort_by(|a, b| a.left.total_cmp(&b.left));
    let mut numbers: Vec<Word> = Vec::new();
    for part in parts {
        let before = numbers.iter_mut().find(|last| {
            level(last, &part)
                && part.left - last.right() < 1.5 * height
                && commas.iter().any(|(x, y)| {
                    *x > last.right() - 0.2 * height
                        && *x < part.left + 0.2 * height
                        && (y - last.middle()).abs() < height
                })
        });
        match before {
            Some(last) => {
                last.width = part.right() - last.left;
                last.text.push_str(&part.text);
            }
            None => numbers.push(part),
        }
    }
    let digits = |text: &str| {
        text.chars()
            .filter(|c| !matches!(c, ',' | '.' | '/' | '-'))
            .count()
    };
    for number in numbers {
        let under = |word: &Word| {
            level(word, &number) && word.left < number.right() && number.left < word.right()
        };
        let first: Vec<&Word> = words.iter().filter(|word| under(word)).collect();
        let known: usize = first.iter().map(|word| digits(&word.text)).sum();
        if first.iter().all(|word| may_be_numeric(&word.text))
            && known + usize::from(first.len() < 2) <= digits(&number.text)
        {
            words.retain(|word| !under(word));
            words.push(number);
        }
    }
    words
}

#[cfg(windows)]
mod system {
    use super::{combine, straighten, usual_height, Picture, Word};
    use crate::{Error, Result};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use windows::{
        core::HSTRING,
        Data::Pdf::{PdfDocument, PdfPageRenderOptions},
        Graphics::Imaging::{
            BitmapAlphaMode, BitmapDecoder, BitmapInterpolationMode, BitmapPixelFormat,
            BitmapTransform, ColorManagementMode, ExifOrientationMode, SoftwareBitmap,
        },
        Media::Ocr::OcrEngine,
        Storage::Streams::{DataWriter, InMemoryRandomAccessStream},
    };

    /// Letters lower than this are read badly.
    const LETTER: f64 = 22.0;
    const SMALLER: f64 = 0.85;

    fn load(stream: &InMemoryRandomAccessStream, scale: f64) -> windows::core::Result<Picture> {
        stream.Seek(0)?;
        let picture = BitmapDecoder::CreateAsync(stream)?.join()?;
        let (width, height) = (picture.PixelWidth()?, picture.PixelHeight()?);
        let most = f64::from(OcrEngine::MaxImageDimension()?);
        let scale = scale.min(most / f64::from(width.max(height).max(1)));
        let scaled = |length: u32| ((f64::from(length) * scale) as u32).max(1);
        let size = BitmapTransform::new()?;
        size.SetScaledWidth(scaled(width))?;
        size.SetScaledHeight(scaled(height))?;
        size.SetInterpolationMode(BitmapInterpolationMode::Fant)?;
        let pixels = picture
            .GetPixelDataTransformedAsync(
                BitmapPixelFormat::Bgra8,
                BitmapAlphaMode::Ignore,
                &size,
                ExifOrientationMode::RespectExifOrientation,
                ColorManagementMode::DoNotColorManage,
            )?
            .join()?
            .DetachPixelData()?;
        // A photo may be stored lying on its side.
        let (width, height) = if picture.OrientedPixelWidth()? == width {
            (scaled(width), scaled(height))
        } else {
            (scaled(height), scaled(width))
        };
        Ok(Picture {
            width: width as usize,
            height: height as usize,
            grey: pixels
                .chunks_exact(4)
                .map(|p| {
                    let sum = u32::from(p[0]) * 29 + u32::from(p[1]) * 150 + u32::from(p[2]) * 77;
                    (sum >> 8) as u8
                })
                .collect(),
        })
    }

    /// The words, and the angle at which they run.
    fn recognise(engine: &OcrEngine, picture: &Picture) -> windows::core::Result<(Vec<Word>, f64)> {
        let writer = DataWriter::new()?;
        writer.WriteBytes(&picture.grey)?;
        let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
            &writer.DetachBuffer()?,
            BitmapPixelFormat::Gray8,
            picture.width as i32,
            picture.height as i32,
        )?;
        let found = engine.RecognizeAsync(&bitmap)?.join()?;
        let mut words = Vec::new();
        for line in found.Lines()? {
            for word in line.Words()? {
                let place = word.BoundingRect()?;
                words.push(Word {
                    text: word.Text()?.to_string_lossy(),
                    left: place.X.into(),
                    top: place.Y.into(),
                    width: place.Width.into(),
                    height: place.Height.into(),
                });
            }
        }
        // Windows gives no angle when it saw none.
        let angle = found.TextAngle().and_then(|angle| angle.Value());
        Ok((words, angle.unwrap_or(0.0)))
    }

    fn page(
        engine: &OcrEngine,
        stream: &InMemoryRandomAccessStream,
    ) -> windows::core::Result<Vec<Word>> {
        let mut picture = load(stream, 1.0)?;
        let (mut words, mut angle) = recognise(engine, &picture)?;
        let letter = usual_height(&words);
        if letter > 0.0 && letter < LETTER {
            picture = load(stream, 1.3 * LETTER / letter)?;
            (words, angle) = recognise(engine, &picture)?;
        }
        if angle.abs() > 0.2 {
            picture = picture.changed(1.0, angle);
            words = recognise(engine, &picture)?.0;
        }
        let commas = picture.without_commas(usual_height(&words));
        if !commas.is_empty() {
            words = combine(words, recognise(engine, &picture)?.0, &commas);
            // What is dropped at one size is often read at another.
            let mut third = recognise(engine, &picture.changed(SMALLER, 0.0))?.0;
            for word in &mut third {
                word.left /= SMALLER;
                word.top /= SMALLER;
                word.width /= SMALLER;
                word.height /= SMALLER;
            }
            words = combine(words, third, &commas);
        }
        straighten(&mut words);
        Ok(words)
    }

    fn pages(bytes: &[u8], password: &str) -> windows::core::Result<Option<Vec<Vec<Word>>>> {
        let Ok(engine) = OcrEngine::TryCreateFromUserProfileLanguages() else {
            return Ok(None);
        };
        let stream = InMemoryRandomAccessStream::new()?;
        let writer = DataWriter::CreateDataWriter(&stream)?;
        writer.WriteBytes(bytes)?;
        writer.StoreAsync()?.join()?;
        writer.DetachStream()?;
        stream.Seek(0)?;
        if !crate::pdf::is_pdf(bytes) {
            return Ok(Some(vec![page(&engine, &stream)?]));
        }
        let document =
            PdfDocument::LoadFromStreamWithPasswordAsync(&stream, &HSTRING::from(password))?
                .join()?;
        let most = OcrEngine::MaxImageDimension()?;
        let mut pages = Vec::new();
        for index in 0..document.PageCount()? {
            let sheet = document.GetPage(index)?;
            let size = sheet.Size()?;
            // 300 dots an inch, unless the page is too large for that.
            let scale = (300.0 / 96.0_f32).min(most as f32 / size.Width.max(size.Height).max(1.0));
            let options = PdfPageRenderOptions::new()?;
            options.SetDestinationWidth((size.Width * scale) as u32)?;
            options.SetDestinationHeight((size.Height * scale) as u32)?;
            let picture = InMemoryRandomAccessStream::new()?;
            sheet
                .RenderWithOptionsToStreamAsync(&picture, &options)?
                .join()?;
            pages.push(picture);
        }
        // Every processor takes the next page.
        let next = AtomicUsize::new(0);
        let read = || {
            let engine = OcrEngine::TryCreateFromUserProfileLanguages()?;
            let mut found = Vec::new();
            loop {
                let index = next.fetch_add(1, Ordering::Relaxed);
                let Some(picture) = pages.get(index) else {
                    return Ok(found);
                };
                found.push((index, page(&engine, picture)?));
            }
        };
        let workers = std::thread::available_parallelism()
            .map_or(1, usize::from)
            .min(pages.len());
        let found: windows::core::Result<Vec<Vec<(usize, Vec<Word>)>>> =
            std::thread::scope(|scope| {
                let running: Vec<_> = (0..workers).map(|_| scope.spawn(read)).collect();
                running
                    .into_iter()
                    .map(|worker| {
                        worker
                            .join()
                            .unwrap_or_else(|e| std::panic::resume_unwind(e))
                    })
                    .collect()
            });
        let mut found: Vec<_> = found?.into_iter().flatten().collect();
        found.sort_by_key(|(index, _)| *index);
        Ok(Some(found.into_iter().map(|(_, words)| words).collect()))
    }

    pub(super) fn read(bytes: &[u8], password: &str) -> Result<Vec<Vec<Word>>> {
        let (bytes, password) = (bytes.to_vec(), password.to_owned());
        let unreadable =
            |e: String| Error::Validation(format!("Cannot read the scanned file: {e}"));
        // Waiting for Windows is not allowed on the thread of a window.
        std::thread::spawn(move || pages(&bytes, &password))
            .join()
            .map_err(|_| unreadable("Windows could not open it".into()))?
            .map_err(|e| unreadable(e.message()))?
            .ok_or_else(|| {
                Error::Validation(
                    "Windows has no text recognition for your languages. Add a language with it, such as English, in the Windows settings".into(),
                )
            })
    }
}

/// The words of every page of a scanned PDF file, or of a picture.
#[cfg(windows)]
pub(crate) fn read(bytes: &[u8], password: &str) -> Result<Vec<Vec<Word>>> {
    system::read(bytes, password)
}

#[cfg(not(windows))]
pub(crate) fn read(_: &[u8], _: &str) -> Result<Vec<Vec<Word>>> {
    Err(crate::Error::Validation(
        "Scanned statements can only be read on Windows".into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(left: f64, top: f64, width: f64, text: &str) -> Word {
        Word {
            text: text.into(),
            left,
            top,
            width,
            height: 20.0,
        }
    }

    #[test]
    fn a_slanted_page_becomes_level() {
        let slope = 2_f64.to_radians().tan();
        let page = |slope: f64| -> Vec<Word> {
            (0..60)
                .map(|at| {
                    let x = f64::from(at % 6) * 300.0;
                    word(x, f64::from(at / 6) * 60.0 + x * slope, 0.0, "a")
                })
                .collect()
        };
        for slope in [slope, 0.0, -slope] {
            let mut words = page(slope);
            straighten(&mut words);
            for line in words.chunks(6) {
                assert!((line[0].top - line[5].top).abs() < 5.0, "{line:?}");
            }
        }
    }

    #[test]
    fn commas_are_taken_out_and_points_stay() {
        let mut picture = Picture {
            width: 60,
            height: 40,
            grey: vec![240; 2400],
        };
        let mut paint = |left: usize, top: usize, wide: usize, high: usize| {
            for y in top..top + high {
                picture.grey[y * 60 + left..y * 60 + left + wide].fill(20);
            }
        };
        paint(5, 5, 3, 20);
        paint(20, 23, 3, 7);
        paint(40, 22, 3, 3);
        assert_eq!(picture.without_commas(20.0), [(21.0, 26.0)]);
        assert_eq!(picture.grey[25 * 60 + 21], 240);
        assert_eq!(picture.grey[23 * 60 + 41], 20);
        assert_eq!(picture.grey[10 * 60 + 6], 20);
    }

    #[test]
    fn a_picture_is_turned_and_made_smaller() {
        let mut picture = Picture {
            width: 100,
            height: 100,
            grey: vec![255; 10_000],
        };
        // From the middle to the right, falling by ten degrees.
        for x in 50..95_usize {
            let y = 50.0 + (x as f64 - 50.0) * 10_f64.to_radians().tan();
            for y in y as usize - 2..=y as usize + 2 {
                picture.grey[y * 100 + x] = 0;
            }
        }
        let level = picture.changed(0.5, 10.0);
        assert_eq!((level.width, level.height), (50, 50));
        assert!(level.grey[25 * 50 + 44] < 60 && level.grey[29 * 50 + 44] > 200);
    }

    #[test]
    fn a_second_reading_fills_in_the_numbers() {
        let first = vec![
            word(0.0, 0.0, 50.0, "Rent"),
            word(100.0, 0.0, 10.0, "1"),
            word(150.0, 0.0, 60.0, ",080.69"),
            word(300.0, 0.0, 60.0, "12,500.00"),
            word(500.0, 0.0, 10.0, "I"),
            word(511.0, 0.0, 2.0, ","),
            word(515.0, 0.0, 60.0, "500.00"),
        ];
        let second = vec![
            word(100.0, 0.0, 10.0, "1"),
            word(120.0, 0.0, 90.0, "50080.69"),
            word(300.0, 0.0, 60.0, "12500.00"),
            word(400.0, 0.0, 60.0, "77.00"),
            word(0.0, 0.0, 50.0, "10"),
            word(500.0, 0.0, 75.0, "1500.00"),
        ];
        let texts: Vec<String> = combine(first, second, &[(115.0, 18.0)])
            .into_iter()
            .map(|word| word.text)
            .collect();
        assert_eq!(
            texts,
            ["Rent", "12,500.00", "150080.69", "77.00", "1500.00"]
        );
    }
}

//! A page's text, for selecting and copying it: the glyphs hayro shows,
//! with what they read as and where they are, in the order the page draws
//! them, grouped into lines and words.

use std::collections::HashMap;
use std::sync::Arc;

use eframe::egui::{Pos2, Rect};
use hayro::hayro_interpret::font::{Glyph, GlyphRun};
use hayro::hayro_interpret::hayro_cmap::BfString;
use hayro::hayro_interpret::hayro_syntax::Pdf;
use hayro::hayro_interpret::{
    interpret_page, BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, Image, ImageDrawProps, InterpreterCache, InterpreterSettings,
    SoftMask, TransformExt,
};
use hayro::kurbo::{self, BezPath};

/// A piece of a page's text: a glyph's (one character, or a few for a
/// ligature), or a space or line break between glyphs.
#[derive(Clone, Debug)]
pub struct Char {
    pub text: String,
    /// Where it is on the page, in points from the top left of the page as
    /// drawn (its own `/Rotate` applied); none for a space or line break
    /// put between glyphs.
    pub rect: Option<Rect>,
    /// Which line it's on.
    pub line: usize,
}

#[derive(Default, Debug)]
pub struct PageText {
    pub chars: Vec<Char>,
}

impl PageText {
    /// The place between characters (0..=len) nearest `p`: on the line at
    /// `p`'s height (else the nearest line), before or after the character
    /// nearest across. None if the page has no text.
    pub fn caret_at(&self, p: Pos2) -> Option<usize> {
        let dist = |r: &Rect| {
            let dy = (r.top() - p.y).max(p.y - r.bottom()).max(0.0);
            let dx = (r.left() - p.x).max(p.x - r.right()).max(0.0);
            (dy, dx)
        };
        let (i, r) = self
            .chars
            .iter()
            .enumerate()
            .filter_map(|(i, c)| c.rect.map(|r| (i, r)))
            .min_by(|(_, a), (_, b)| dist(a).partial_cmp(&dist(b)).unwrap_or(std::cmp::Ordering::Equal))?;
        Some(if p.x > r.center().x { i + 1 } else { i })
    }

    /// Whether `p` is on a character (or near enough to one).
    pub fn is_over_text(&self, p: Pos2) -> bool {
        self.chars.iter().filter_map(|c| c.rect).any(|r| r.expand(r.height() * 0.15).contains(p))
    }

    /// The word around caret `at` (as a range of characters): letters and
    /// digits, or else the one character there.
    pub fn word_at(&self, at: usize) -> (usize, usize) {
        let n = self.chars.len();
        if n == 0 {
            return (0, 0);
        }
        let word = |i: usize| self.chars[i].text.chars().all(|c| c.is_alphanumeric() || c == '\'' || c == '’');
        // The character the caret is on: the one after it, or before it at
        // a word's end.
        let i = if at < n && (word(at) || at == 0 || !word(at - 1)) { at } else { at - 1 };
        if !word(i) || self.chars[i].rect.is_none() {
            return (i, i + 1);
        }
        let line = self.chars[i].line;
        let same = |j: usize| self.chars[j].line == line && word(j);
        let start = (0..i).rev().take_while(|&j| same(j)).last().unwrap_or(i);
        let end = (i + 1..n).take_while(|&j| same(j)).last().map_or(i + 1, |j| j + 1);
        (start, end)
    }

    /// The line around caret `at` (as a range of characters, with its
    /// line break).
    pub fn line_at(&self, at: usize) -> (usize, usize) {
        let n = self.chars.len();
        if n == 0 {
            return (0, 0);
        }
        let line = self.chars[at.min(n - 1)].line;
        let start = self.chars.iter().position(|c| c.line == line).unwrap_or(0);
        let end = self.chars.iter().rposition(|c| c.line == line).map_or(n, |j| j + 1);
        (start, end)
    }

    /// The text of characters `from..to`.
    pub fn text(&self, from: usize, to: usize) -> String {
        let to = to.min(self.chars.len());
        self.chars.get(from.min(to)..to).unwrap_or_default().iter().map(|c| c.text.as_str()).collect()
    }

    /// Where characters `from..to` are: a rect for each line.
    pub fn highlight(&self, from: usize, to: usize) -> Vec<Rect> {
        let mut out: Vec<(usize, Rect)> = Vec::new();
        let to = to.min(self.chars.len());
        for c in self.chars.get(from.min(to)..to).unwrap_or_default() {
            let Some(r) = c.rect else { continue };
            match out.last_mut() {
                Some((line, u)) if *line == c.line => *u = u.union(r),
                _ => out.push((c.line, r)),
            }
        }
        out.into_iter().map(|(_, r)| r).collect()
    }
}

/// The text of page `index` (with no text if it has none, or can't be read).
pub fn extract(pdf: &Pdf, index: usize) -> PageText {
    let pages = pdf.pages();
    let Some(page) = pages.get(index) else { return PageText::default() };
    let transform = page.initial_transform(true).to_kurbo();
    let (w, h) = page.render_dimensions();
    let cache = InterpreterCache::new();
    let mut ctx = Context::new(transform, kurbo::Rect::new(0.0, 0.0, w as f64, h as f64), &cache, page.xref(), InterpreterSettings::default());
    let mut device = Collector::default();
    interpret_page(page, &mut ctx, &mut device);
    lay_out(device.glyphs)
}

/// Glyphs as drawn: what they read as, and their box on the page.
#[derive(Default)]
struct Collector {
    glyphs: Vec<(String, Rect)>,
}

impl<'a> Device<'a> for Collector {
    fn draw_path(&mut self, _: &BezPath, _: DrawProps<'a>, _: &DrawMode) {}
    fn push_clip_path(&mut self, _: &ClipPath) {}
    fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'a>>, _: BlendMode) {}
    fn draw_image(&mut self, _: Image<'a, '_>, _: ImageDrawProps<'a>) {}
    fn pop_clip(&mut self) {}
    fn pop_transparency_group(&mut self) {}

    fn draw_glyph_run(&mut self, run: &GlyphRun<'_, 'a>, props: DrawProps<'a>, _: &DrawMode) {
        for g in run.glyphs() {
            let text = match g.as_unicode() {
                Some(BfString::Char(c)) => c.to_string(),
                Some(BfString::String(s)) => s,
                None => continue,
            };
            let text: String = text.chars().filter(|c| !c.is_control()).map(|c| if c.is_whitespace() { ' ' } else { c }).collect();
            if text.is_empty() {
                continue;
            }
            let advance = match &**g {
                Glyph::Outline(o) => o.advance_width(),
                Glyph::Type3(t) => t.advance_width(),
            };
            let advance = advance.filter(|a| a.is_finite() && *a > 0.0).unwrap_or(500.0) as f64;
            // A box from the font's usual descent to its ascent (glyphs are
            // in thousandths of the font size, y up).
            let r = (props.transform * g.transform()).transform_rect_bbox(kurbo::Rect::new(0.0, -220.0, advance, 880.0));
            if !(r.width().is_finite() && r.height().is_finite()) || r.height() <= 0.0 {
                continue;
            }
            let rect = Rect::from_min_max(Pos2::new(r.x0 as f32, r.y0 as f32), Pos2::new(r.x1 as f32, r.y1 as f32));
            self.glyphs.push((text, rect));
        }
    }
}

/// Glyphs into lines, with spaces between words and line breaks between
/// lines where the page has none.
fn lay_out(glyphs: Vec<(String, Rect)>) -> PageText {
    let mut chars: Vec<Char> = Vec::with_capacity(glyphs.len());
    let mut prev: Option<(String, Rect)> = None;
    let mut line = 0;
    for (text, r) in glyphs {
        if let Some((pt, p)) = &prev {
            let size = p.height().min(r.height());
            // Drawn twice (filled, then stroked; or a fake bold): once.
            if *pt == text && (p.min - r.min).length() < size * 0.1 && (p.max - r.max).length() < size * 0.1 {
                continue;
            }
            let overlap = p.bottom().min(r.bottom()) - p.top().max(r.top());
            let same_line = overlap > size * 0.5 && r.center().x > p.left() && r.left() < p.right() + size * 3.0;
            if !same_line {
                line += 1;
                if !pt.ends_with(' ') {
                    chars.push(Char { text: "\n".into(), rect: None, line: line - 1 });
                }
            } else if r.left() - p.right() > size * 0.12 && !pt.ends_with(' ') && !text.starts_with(' ') {
                chars.push(Char { text: " ".into(), rect: None, line });
            }
        }
        chars.push(Char { text: text.clone(), rect: Some(r), line });
        prev = Some((text, r));
    }
    PageText { chars }
}

/// The text of a document's pages, read as they're needed.
#[derive(Default)]
pub struct TextCache {
    doc: Option<(u64, Option<Pdf>)>,
    pages: HashMap<usize, Arc<PageText>>,
}

impl TextCache {
    /// Page `source` of document `doc` (with these bytes).
    pub fn page(&mut self, doc: u64, bytes: &Arc<Vec<u8>>, source: usize) -> Arc<PageText> {
        if self.doc.as_ref().map(|(id, _)| *id) != Some(doc) {
            let pdf = std::panic::catch_unwind(|| Pdf::new(bytes.clone()).ok()).ok().flatten();
            self.doc = Some((doc, pdf));
            self.pages.clear();
        }
        let pdf = self.doc.as_ref().and_then(|(_, pdf)| pdf.as_ref());
        self.pages
            .entry(source)
            .or_insert_with(|| {
                // (A page that panics hayro is one without text.)
                let text = pdf.and_then(|pdf| std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| extract(pdf, source))).ok());
                Arc::new(text.unwrap_or_default())
            })
            .clone()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A PDF with one Letter page with this text (lines of words) in
    /// Helvetica, 12 points, 20 points apart.
    pub fn text_pdf(lines: &[&str]) -> Vec<u8> {
        let mut content = String::from("BT /F1 12 Tf 72 700 Td 20 TL\n");
        for l in lines {
            content.push_str(&format!("({l}) Tj T*\n"));
        }
        content.push_str("ET");
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>".to_owned(),
            format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_owned(),
        ];
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (i, o) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend(format!("{} 0 obj\n{o}\nendobj\n", i + 1).bytes());
        }
        let xref = out.len();
        out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).bytes());
        for o in offsets {
            out.extend(format!("{o:010} 00000 n \n").bytes());
        }
        out.extend(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1).bytes());
        out
    }

    fn page(lines: &[&str]) -> PageText {
        let pdf = Pdf::new(Arc::new(text_pdf(lines))).unwrap();
        extract(&pdf, 0)
    }

    /// Prints the start of each sample PDF's first page's text (in the
    /// folder `CLEANPDF_SAMPLES`), and how long reading it took.
    #[test]
    #[ignore]
    fn read_samples() {
        let dir = std::path::PathBuf::from(std::env::var("CLEANPDF_SAMPLES").expect("CLEANPDF_SAMPLES"));
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf")) {
                continue;
            }
            let Ok(pdf) = Pdf::new(Arc::new(std::fs::read(&path).unwrap())) else { continue };
            let start = std::time::Instant::now();
            let t = extract(&pdf, 0);
            let text = t.text(0, t.chars.len());
            println!("== {} ({:?}, {} chars)\n{}\n", path.display(), start.elapsed(), t.chars.len(), text.chars().take(600).collect::<String>());
        }
    }

    /// Writes `CLEANPDF_SAMPLE`'s first page with its glyphs' boxes drawn
    /// over it, to `CLEANPDF_SAMPLE`.png, to see that they fit.
    #[test]
    #[ignore]
    fn draw_sample_boxes() {
        let path = std::env::var("CLEANPDF_SAMPLE").expect("CLEANPDF_SAMPLE");
        let pdf = Pdf::new(Arc::new(std::fs::read(&path).unwrap())).unwrap();
        let t = extract(&pdf, 0);
        let (_, h) = pdf.pages()[0].render_dimensions();
        let scale = 2.0;
        let mut img = crate::render::render(&pdf, 0, (h * scale) as u32).unwrap();
        let width = img.size[0];
        for r in t.chars.iter().filter_map(|c| c.rect) {
            let r = Rect::from_min_max((r.min.to_vec2() * scale).to_pos2(), (r.max.to_vec2() * scale).to_pos2());
            for x in r.left() as usize..(r.right() as usize).min(width) {
                for y in r.top() as usize..(r.bottom() as usize).min(img.size[1]) {
                    let px = &mut img.pixels[y * width + x];
                    *px = eframe::egui::Color32::from_rgb(px.r() / 2 + 100, px.g() / 2 + 60, px.b() / 2);
                }
            }
        }
        let file = std::fs::File::create(format!("{path}.png")).unwrap();
        let mut enc = png::Encoder::new(std::io::BufWriter::new(file), img.size[0] as u32, img.size[1] as u32);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let bytes: Vec<u8> = img.pixels.iter().flat_map(|c| c.to_array()).collect();
        enc.write_header().unwrap().write_image_data(&bytes).unwrap();
    }

    #[test]
    fn reads_text_in_lines() {
        let t = page(&["Hello world", "Second line"]);
        assert_eq!(t.text(0, t.chars.len()), "Hello world\nSecond line");
        let first = t.chars[0].rect.unwrap();
        // 72 points in, the baseline 92 points down.
        assert!((first.left() - 72.0).abs() < 0.5, "{first:?}");
        assert!(first.top() < 92.0 && first.bottom() > 92.0, "{first:?}");
    }

    #[test]
    fn finds_carets_words_and_lines() {
        let t = page(&["Hello world", "Second line"]);
        let h = t.chars[0].rect.unwrap();
        // Just inside "H"'s left half: before it; past the line's end: after it.
        assert_eq!(t.caret_at(Pos2::new(h.left() + 1.0, h.center().y)), Some(0));
        assert_eq!(t.caret_at(Pos2::new(500.0, h.center().y)), Some(11));
        // Below the second line: on it.
        let s = t.chars[12].rect.unwrap();
        assert_eq!(t.caret_at(Pos2::new(s.left() + 1.0, 400.0)), Some(12));
        assert_eq!(t.word_at(8), (6, 11));
        assert_eq!(t.text(6, 11), "world");
        assert_eq!(t.word_at(11), (6, 11), "at a word's end");
        assert_eq!(t.line_at(14), (12, 23));
        assert_eq!(t.highlight(3, 15).len(), 2);
        assert!(t.is_over_text(h.center()));
        assert!(!t.is_over_text(Pos2::new(500.0, 500.0)));
    }
}

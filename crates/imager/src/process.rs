//! 圖片處理：辨識格式（看檔頭，不信任 Content-Type）、移除中繼資料（EXIF/GPS 等）、
//! 依「規格」決定要不要轉成 WebP。解碼有尺寸與記憶體上限，防止解壓縮炸彈。

use anyhow::{anyhow, bail, Result};
use image::{AnimationDecoder, DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits};
use std::io::Cursor;

const MAX_GIF_FRAMES: usize = 600;

/// 處理規格
#[derive(Debug, Clone, Copy)]
pub struct Profile {
    pub name: &'static str,
    /// 超過這個大小就轉 WebP
    pub compress_over: usize,
    /// 轉檔時最長邊上限（WebP 本身上限是 16383）
    pub max_edge: u32,
    pub quality: f32,
    /// PNG 來源（多半是截圖）用的品質
    pub png_quality: f32,
    /// 動圖：最長邊與品質
    pub gif_edge: u32,
    pub gif_quality: f32,
    /// 輸出硬上限：壓不到就放棄（交給標準版）
    pub max_bytes: Option<usize>,
}

impl Profile {
    /// 一般版（網站設定 imager.std.*）
    pub fn standard(s: &pintt_common::settings::Settings) -> Profile {
        Profile {
            max_bytes: Some(s.int("imager.std.max_kb") as usize * 1024),
            compress_over: s.int("imager.std.compress_over_kb") as usize * 1024,
            max_edge: s.int("imager.std.max_edge") as u32,
            quality: s.int("imager.std.quality") as f32,
            png_quality: s.int("imager.std.png_quality") as f32,
            gif_edge: s.int("imager.gif.max_edge") as u32,
            gif_quality: s.int("imager.gif.quality") as f32,
            ..STANDARD
        }
    }
    /// 爆文高畫質版（網站設定 imager.hq.*）
    pub fn high(s: &pintt_common::settings::Settings) -> Profile {
        let cap = s.int("imager.hq.max_kb") as usize * 1024;
        Profile {
            compress_over: cap,
            max_edge: s.int("imager.hq.max_edge") as u32,
            quality: s.int("imager.hq.quality") as f32,
            png_quality: s.int("imager.hq.quality") as f32,
            gif_quality: s.int("imager.hq.quality") as f32,
            max_bytes: Some(cap),
            ..HIGH
        }
    }
}

/// 一般圖片的預設值：全部轉 WebP（2048、品質 75、sharp YUV；PNG 85；動圖縮到 640）
pub const STANDARD: Profile = Profile {
    name: "std_v3",
    compress_over: 0,
    max_edge: 2048,
    quality: 75.0,
    png_quality: 85.0,
    gif_edge: 640,
    gif_quality: 60.0,
    max_bytes: None,
};

/// 爆文圖片的預設值：原始畫質，上限 5MB
pub const HIGH: Profile = Profile {
    name: "hq_v1",
    compress_over: 5 * 1024 * 1024,
    max_edge: 4096,
    quality: 90.0,
    png_quality: 90.0,
    gif_edge: 4096,
    gif_quality: 90.0,
    max_bytes: Some(5 * 1024 * 1024),
};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Jpeg,
    Png,
    Gif,
    WebP,
}

impl Kind {
    pub fn mime(self) -> &'static str {
        match self {
            Kind::Jpeg => "image/jpeg",
            Kind::Png => "image/png",
            Kind::Gif => "image/gif",
            Kind::WebP => "image/webp",
        }
    }
    pub fn ext(self) -> &'static str {
        match self {
            Kind::Jpeg => "jpg",
            Kind::Png => "png",
            Kind::Gif => "gif",
            Kind::WebP => "webp",
        }
    }
    pub fn from_mime(m: &str) -> Option<Kind> {
        match m {
            "image/jpeg" => Some(Kind::Jpeg),
            "image/png" => Some(Kind::Png),
            "image/gif" => Some(Kind::Gif),
            "image/webp" => Some(Kind::WebP),
            _ => None,
        }
    }
    fn format(self) -> ImageFormat {
        match self {
            Kind::Jpeg => ImageFormat::Jpeg,
            Kind::Png => ImageFormat::Png,
            Kind::Gif => ImageFormat::Gif,
            Kind::WebP => ImageFormat::WebP,
        }
    }
}

pub enum Sniffed {
    Image(Kind),
    Video,
    Other,
}

pub fn sniff(b: &[u8]) -> Sniffed {
    if b.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Sniffed::Image(Kind::Jpeg)
    } else if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        Sniffed::Image(Kind::Png)
    } else if b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a") {
        Sniffed::Image(Kind::Gif)
    } else if b.len() >= 12 && &b[0..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        Sniffed::Image(Kind::WebP)
    } else if b.len() >= 12 && &b[4..8] == b"ftyp" {
        // MP4／MOV 是影片；AVIF／HEIC 雖是圖片但目前不支援
        match &b[8..12] {
            b"avif" | b"avis" | b"heic" | b"heix" | b"mif1" | b"msf1" => Sniffed::Other,
            _ => Sniffed::Video,
        }
    } else if b.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        Sniffed::Video // WebM／MKV
    } else {
        Sniffed::Other
    }
}

pub struct Output {
    pub bytes: Vec<u8>,
    pub kind: Kind,
    pub width: u32,
    pub height: u32,
    pub compressed: bool,
}

/// 壓縮後（降品質、縮尺寸都試過）仍超過設定的上限：不備份，標成「太大」
#[derive(Debug)]
pub struct OverCap;

impl std::fmt::Display for OverCap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("壓縮後仍超過上限")
    }
}

impl std::error::Error for OverCap {}

fn limits() -> Limits {
    let mut l = Limits::default();
    l.max_image_width = Some(20_000);
    l.max_image_height = Some(20_000);
    l.max_alloc = Some(512 * 1024 * 1024);
    l
}

fn reader(b: &[u8], kind: Kind) -> ImageReader<Cursor<&[u8]>> {
    let mut r = ImageReader::with_format(Cursor::new(b), kind.format());
    r.limits(limits());
    r
}

/// CPU 密集，請在 spawn_blocking 裡呼叫。
pub fn process(input: &[u8], kind: Kind, p: &Profile) -> Result<Output> {
    let mut dec = reader(input, kind).into_decoder()?;
    let (w, h) = dec.dimensions();
    let orientation = dec.orientation()?;
    drop(dec);
    let rotated = orientation != image::metadata::Orientation::NoTransforms;

    let keep = || -> Result<Output> {
        let bytes = match kind {
            Kind::Jpeg => strip_jpeg(input)?,
            Kind::Png => strip_png(input)?,
            Kind::WebP => strip_webp(input)?,
            Kind::Gif => input.to_vec(),
        };
        Ok(Output { bytes, kind, width: w, height: h, compressed: false })
    };

    let fits = |n: usize| p.max_bytes.is_none_or(|m| n <= m);

    if input.len() <= p.compress_over && !rotated {
        return keep();
    }

    // 需要轉檔：超過門檻，或 JPEG 帶有旋轉資訊（移除 EXIF 前要先把方向套用到像素上）
    if kind == Kind::Gif && is_animated_gif(input)? {
        // 動圖太大／影格太多、或轉完更大時保留原檔
        return match encode_animated_gif(input, p.gif_quality, p.gif_edge) {
            Ok(out) if out.bytes.len() < input.len() && fits(out.bytes.len()) => Ok(out),
            _ if fits(input.len()) => keep(),
            _ => Err(OverCap.into()),
        };
    }
    // 有硬上限時，逐步降低品質與尺寸直到符合
    let (mut q, mut edge) = (p.quality, p.max_edge);
    for _ in 0..4 {
        let q_kind = if kind == Kind::Png { p.png_quality.max(q) } else { q };
        let out = encode_static(input, kind, edge, q_kind)?;
        if out.bytes.len() >= input.len() && !rotated && fits(input.len()) {
            // 轉完反而更大：保留原檔（仍移除中繼資料）
            return keep();
        }
        if fits(out.bytes.len()) {
            return Ok(out);
        }
        q = (q - 10.0).max(50.0);
        edge = edge * 3 / 4;
    }
    Err(OverCap.into())
}

fn encode_static(input: &[u8], kind: Kind, max_edge: u32, quality: f32) -> Result<Output> {
    let mut dec = reader(input, kind).into_decoder()?;
    let orientation = dec.orientation()?;
    let mut img = DynamicImage::from_decoder(dec)?;
    img.apply_orientation(orientation);
    if img.width().max(img.height()) > max_edge {
        img = img.resize(max_edge, max_edge, image::imageops::FilterType::Lanczos3);
    }
    webp_out(&img, quality)
}

fn webp_out(img: &DynamicImage, quality: f32) -> Result<Output> {
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    let enc = webp::Encoder::from_rgba(rgba.as_raw(), w, h);
    let mut cfg = webp::WebPConfig::new().map_err(|_| anyhow!("WebPConfig"))?;
    cfg.quality = quality;
    cfg.lossless = 0;
    cfg.method = 4;
    // 轉 YUV 時用比較精確的方法，減少文字與細線邊緣的顏色暈開
    cfg.use_sharp_yuv = 1;
    let mem = enc.encode_advanced(&cfg).map_err(|e| anyhow!("WebP 編碼失敗：{e:?}"))?;
    Ok(Output { bytes: mem.to_vec(), kind: Kind::WebP, width: w, height: h, compressed: true })
}

/// 卡片縮圖的短邊與長邊上限（卡片的格子最寬約 400 CSS px，2 倍螢幕約 800 px；和 imgur 的 640px 縮小版差不多）
pub const THUMB_SHORT: u32 = 480;
pub const THUMB_LONG: u32 = 960;
const THUMB_QUALITY: f32 = 72.0;
/// 超過這個長寬比的圖先從中間裁掉多的部分：卡片用 object-fit: cover 置中裁切，所有格子都比 5:2 方正，
/// 所以看起來和原圖一樣，但長條漫畫、長截圖不會縮成細細一條
const THUMB_MAX_RATIO: (u32, u32) = (5, 2);

/// 首頁卡片用的縮圖（WebP）。CPU 密集，請在 spawn_blocking 裡呼叫。
pub fn thumb(input: &[u8], kind: Kind) -> Result<Output> {
    let mut dec = reader(input, kind).into_decoder()?;
    let orientation = dec.orientation()?;
    let mut img = DynamicImage::from_decoder(dec)?;
    img.apply_orientation(orientation);
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        bail!("圖片是空的");
    }
    let max_long = w.min(h).saturating_mul(THUMB_MAX_RATIO.0) / THUMB_MAX_RATIO.1;
    if w > max_long {
        img = img.crop_imm((w - max_long) / 2, 0, max_long, h);
    } else if h > max_long {
        img = img.crop_imm(0, (h - max_long) / 2, w, max_long);
    }
    let (w, h) = (img.width(), img.height());
    let scale = (f64::from(THUMB_SHORT) / f64::from(w.min(h))).min(f64::from(THUMB_LONG) / f64::from(w.max(h)));
    if scale < 1.0 {
        let nw = ((f64::from(w) * scale).round() as u32).max(1);
        let nh = ((f64::from(h) * scale).round() as u32).max(1);
        img = img.resize_exact(nw, nh, image::imageops::FilterType::CatmullRom);
    }
    webp_out(&img, THUMB_QUALITY)
}

/// 動圖抽幾格拼成一張（3 欄、由左到右、由上到下），給 AI 讀每一格的字幕。只有一格就回 None。
/// 邊解碼邊縮小、最多同時留 2×SHEET 格：留滿了就丟掉一半、間隔加倍，所以長動圖也不會吃掉大量記憶體。
const SHEET: usize = 6;
const SHEET_EDGE: u32 = 400;

pub fn sheet(input: &[u8], kind: Kind) -> Result<Option<(Output, usize)>> {
    let frames = match kind {
        Kind::Gif => {
            let mut d = image::codecs::gif::GifDecoder::new(Cursor::new(input))?;
            d.set_limits(limits())?;
            let (w, h) = d.dimensions();
            if u64::from(w) * u64::from(h) * 12 > limits().max_alloc.unwrap() {
                bail!("GIF 畫布超過記憶體上限");
            }
            d.into_frames()
        }
        Kind::WebP => {
            let mut d = image::codecs::webp::WebPDecoder::new(Cursor::new(input))?;
            d.set_limits(limits())?;
            if !d.has_animation() {
                return Ok(None);
            }
            d.into_frames()
        }
        _ => return Ok(None),
    };
    let (mut kept, mut step): (Vec<DynamicImage>, usize) = (Vec::new(), 1);
    for (i, f) in frames.take(MAX_GIF_FRAMES * 2).enumerate() {
        // 後段損壞的動圖：用已經解出來的
        let Ok(f) = f else { break };
        if i % step != 0 {
            continue;
        }
        if kept.len() == SHEET * 2 {
            let mut k = 0;
            kept.retain(|_| { k += 1; k % 2 == 1 });
            step *= 2;
            if i % step != 0 {
                continue;
            }
        }
        kept.push(DynamicImage::ImageRgba8(f.into_buffer()).thumbnail(SHEET_EDGE, SHEET_EDGE));
    }
    if kept.len() < 2 {
        return Ok(None);
    }
    let n = kept.len().min(SHEET);
    let pick: Vec<&DynamicImage> = (0..n).map(|i| &kept[i * (kept.len() - 1) / (n - 1)]).collect();
    let (w, h) = (pick[0].width(), pick[0].height());
    let cols = n.min(3) as u32;
    let mut out = image::RgbaImage::from_pixel(cols * w, (n as u32).div_ceil(cols) * h, image::Rgba([255, 255, 255, 255]));
    for (i, f) in pick.iter().enumerate() {
        image::imageops::overlay(&mut out, &f.to_rgba8(), i64::from(i as u32 % cols * w), i64::from(i as u32 / cols * h));
    }
    Ok(Some((webp_out(&DynamicImage::ImageRgba8(out), 80.0)?, n)))
}

fn is_animated_gif(input: &[u8]) -> Result<bool> {
    let mut dec = image::codecs::gif::GifDecoder::new(Cursor::new(input))?;
    dec.set_limits(limits())?;
    // GIF 解碼器在第一格就會保留整張畫布。畫布、當前格和合成結果需要同時容納。
    let (w, h) = dec.dimensions();
    if u64::from(w) * u64::from(h) * 12 > limits().max_alloc.unwrap() {
        bail!("GIF 畫布超過記憶體上限");
    }
    // 第二格即使損壞也屬於動圖，讓轉檔失敗時的原檔保留／大小上限規則接手。
    Ok(dec.into_frames().take(2).count() > 1)
}

fn encode_animated_gif(input: &[u8], quality: f32, max_edge: u32) -> Result<Output> {
    let mut dec = image::codecs::gif::GifDecoder::new(Cursor::new(input))?;
    dec.set_limits(limits())?;
    let (sw, sh) = dec.dimensions();
    // 縮到最長邊 max_edge（只縮不放大）
    let scale = (f64::from(max_edge) / f64::from(sw.max(sh))).min(1.0);
    let (w, h) = (((f64::from(sw) * scale).round() as u32).max(1), ((f64::from(sh) * scale).round() as u32).max(1));
    if (w as u64) * (h as u64) > 2_000_000 {
        bail!("動圖尺寸太大，不轉檔");
    }
    let mut frames = Vec::new();
    let mut t: i32 = 0;
    for f in dec.into_frames() {
        let f = f?;
        if frames.len() >= MAX_GIF_FRAMES {
            bail!("動圖影格太多，不轉檔");
        }
        let (num, den) = f.delay().numer_denom_ms();
        let ms = if den == 0 { 100 } else { (num / den).max(20) } as i32;
        let buf = f.into_buffer();
        let buf = if (w, h) == (sw, sh) { buf } else { image::imageops::resize(&buf, w, h, image::imageops::FilterType::Triangle) };
        frames.push((buf, t));
        t = t.saturating_add(ms);
    }
    let mut cfg = webp::WebPConfig::new().map_err(|_| anyhow!("WebPConfig"))?;
    cfg.quality = quality;
    cfg.lossless = 0;
    let mut enc = webp::AnimEncoder::new(w, h, &cfg);
    for (buf, ts) in &frames {
        enc.add_frame(webp::AnimFrame::from_rgba(buf.as_raw(), w, h, *ts));
    }
    let mem = enc.try_encode().map_err(|e| anyhow!("動態 WebP 編碼失敗：{e:?}"))?;
    Ok(Output { bytes: mem.to_vec(), kind: Kind::WebP, width: w, height: h, compressed: true })
}

/// 移除 JPEG 的 APP1（EXIF／XMP，含 GPS）、APP13（IPTC）與註解。
pub fn strip_jpeg(b: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(b.len());
    out.extend_from_slice(&b[..2]);
    let mut i = 2;
    loop {
        // 標記前可以有填充用的 0xFF
        while i < b.len() && b[i] == 0xFF && i + 1 < b.len() && b[i + 1] == 0xFF {
            i += 1;
        }
        if i + 4 > b.len() || b[i] != 0xFF {
            bail!("JPEG 結構錯誤");
        }
        let marker = b[i + 1];
        if marker == 0xDA {
            // 掃描資料開始：後面全部照抄
            out.extend_from_slice(&b[i..]);
            return Ok(out);
        }
        if (0xD0..=0xD7).contains(&marker) || marker == 0x01 {
            out.extend_from_slice(&b[i..i + 2]);
            i += 2;
            continue;
        }
        let len = u16::from_be_bytes([b[i + 2], b[i + 3]]) as usize;
        if len < 2 || i + 2 + len > b.len() {
            bail!("JPEG 區段長度錯誤");
        }
        let drop = matches!(marker, 0xE1 | 0xED | 0xFE);
        if !drop {
            out.extend_from_slice(&b[i..i + 2 + len]);
        }
        i += 2 + len;
    }
}

/// 移除 PNG 的文字、EXIF、時間區塊。
pub fn strip_png(b: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(b.len());
    out.extend_from_slice(&b[..8]);
    let mut i = 8;
    while i + 12 <= b.len() {
        let len = u32::from_be_bytes(b[i..i + 4].try_into()?) as usize;
        let end = i.checked_add(12 + len).filter(|&e| e <= b.len()).ok_or_else(|| anyhow!("PNG 區塊長度錯誤"))?;
        let ty = &b[i + 4..i + 8];
        if !matches!(ty, b"tEXt" | b"zTXt" | b"iTXt" | b"eXIf" | b"tIME") {
            out.extend_from_slice(&b[i..end]);
        }
        i = end;
        if ty == b"IEND" {
            return Ok(out);
        }
    }
    bail!("PNG 缺少 IEND")
}

/// 移除 WebP 的 EXIF／XMP 區塊，並更新 VP8X 旗標與 RIFF 長度。
pub fn strip_webp(b: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(b.len());
    out.extend_from_slice(&b[..12]);
    let mut i = 12;
    while i + 8 <= b.len() {
        let len = u32::from_le_bytes(b[i + 4..i + 8].try_into()?) as usize;
        let padded = len + (len & 1);
        let end = i.checked_add(8 + padded).ok_or_else(|| anyhow!("WebP 長度錯誤"))?.min(b.len());
        let ty = &b[i..i + 4];
        if ty == b"VP8X" && i + 9 <= b.len() {
            let start = out.len();
            out.extend_from_slice(&b[i..end]);
            out[start + 8] &= !(0x08 | 0x04); // 清掉 EXIF、XMP 旗標
        } else if ty != b"EXIF" && ty != b"XMP " {
            out.extend_from_slice(&b[i..end]);
        }
        i = end;
    }
    let riff = (out.len() - 8) as u32;
    out[4..8].copy_from_slice(&riff.to_le_bytes());
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(img: &image::GrayImage) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        DynamicImage::ImageLuma8(img.clone()).write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    #[test]
    fn thumb_sizes() {
        let make = |w: u32, h: u32| png(&image::GrayImage::from_fn(w, h, |x, y| image::Luma([((x + y) % 256) as u8])));
        // 一般照片：短邊縮到 480
        let t = thumb(&make(1600, 1200), Kind::Png).unwrap();
        assert_eq!((t.kind, t.width, t.height), (Kind::WebP, 640, 480));
        // 長條漫畫：先從中間裁到 5:2，再縮
        let t = thumb(&make(800, 6000), Kind::Png).unwrap();
        assert_eq!((t.width, t.height), (384, 960));
        // 寬景：同樣處理
        let t = thumb(&make(5000, 500), Kind::Png).unwrap();
        assert_eq!((t.width, t.height), (960, 384));
        // 本來就小的不放大
        let t = thumb(&make(300, 200), Kind::Png).unwrap();
        assert_eq!((t.width, t.height), (300, 200));
    }

    #[test]
    fn near_duplicates() {
        // 漸層底圖
        let base = image::GrayImage::from_fn(200, 120, |x, y| image::Luma([((x + y) % 256) as u8]));
        // 同一張圖加一點雜訊（模擬重新編碼）
        let noisy = image::GrayImage::from_fn(200, 120, |x, y| image::Luma([(((x + y) % 256) as u8).saturating_add(((x * 7 + y * 3) % 3) as u8)]));
        // 同模板、局部改字（一小塊變黑）
        let mut edited = base.clone();
        for y in 50..62 { for x in 120..150 { edited.put_pixel(x, y, image::Luma([0])); } }
        let (a, b, c) = (png(&base), png(&noisy), png(&edited));
        let (fa, fb, fc) = (fingerprint(&a, Kind::Png).unwrap(), fingerprint(&b, Kind::Png).unwrap(), fingerprint(&c, Kind::Png).unwrap());
        assert!((fa.dhash ^ fb.dhash).count_ones() <= 2);
        assert!(thumb_diff(&fa.thumb, &fb.thumb) < 3.0);
        assert!(block_diff(&a, Kind::Png, &b, Kind::Png).unwrap() < 10.0);
        // 局部改動：整體平均差很小，但區塊比對擋得下來
        assert!(thumb_diff(&fa.thumb, &fc.thumb) < 10.0);
        assert!(block_diff(&a, Kind::Png, &c, Kind::Png).unwrap() > 20.0);
        assert!(!fa.animated);
    }
    use image::{ImageBuffer, Rgb};

    fn sample_jpeg() -> Vec<u8> {
        let img: ImageBuffer<Rgb<u8>, Vec<u8>> = ImageBuffer::from_fn(64, 48, |x, y| Rgb([x as u8 * 4, y as u8 * 5, 128]));
        let mut v = Vec::new();
        DynamicImage::ImageRgb8(img).write_to(&mut Cursor::new(&mut v), ImageFormat::Jpeg).unwrap();
        // 在 SOI 後面插一段假的 EXIF（含 GPS 字樣）
        let exif = b"Exif\0\0GPS-SECRET";
        let mut seg = vec![0xFF, 0xE1];
        seg.extend_from_slice(&((exif.len() + 2) as u16).to_be_bytes());
        seg.extend_from_slice(exif);
        v.splice(2..2, seg);
        v
    }

    #[test]
    fn jpeg_exif_removed() {
        let j = sample_jpeg();
        assert!(j.windows(10).any(|w| w == b"GPS-SECRET"));
        // 保留原檔的路徑（不轉檔）也要移除 EXIF
        let keep = Profile { compress_over: usize::MAX, ..STANDARD };
        let out = process(&j, Kind::Jpeg, &keep).unwrap();
        assert!(!out.bytes.windows(10).any(|w| w == b"GPS-SECRET"));
        assert_eq!((out.width, out.height, out.compressed), (64, 48, false));
        image::load_from_memory_with_format(&out.bytes, ImageFormat::Jpeg).unwrap();
    }

    #[test]
    fn big_image_becomes_webp() {
        // 雜訊圖：PNG 壓不小，會超過 1MB
        let mut rng = fastrand::Rng::with_seed(7);
        let img: ImageBuffer<Rgb<u8>, Vec<u8>> = ImageBuffer::from_fn(800, 600, |_, _| Rgb([rng.u8(..), rng.u8(..), rng.u8(..)]));
        let mut v = Vec::new();
        DynamicImage::ImageRgb8(img).write_to(&mut Cursor::new(&mut v), ImageFormat::Png).unwrap();
        assert!(v.len() > STANDARD.compress_over && v.len() < HIGH.compress_over);
        let out = process(&v, Kind::Png, &STANDARD).unwrap();
        assert_eq!(out.kind, Kind::WebP);
        assert!(out.compressed && out.bytes.len() < v.len());
        assert!(matches!(sniff(&out.bytes), Sniffed::Image(Kind::WebP)));
        // 爆文規格：5MB 以內保留原檔
        let hq = process(&v, Kind::Png, &HIGH).unwrap();
        assert_eq!((hq.kind, hq.compressed, hq.bytes.len()), (Kind::Png, false, v.len()));
    }

    #[test]
    fn high_profile_respects_cap() {
        // 很大的雜訊圖：轉檔後仍要壓到 5MB 以內
        let mut rng = fastrand::Rng::with_seed(9);
        let img: ImageBuffer<Rgb<u8>, Vec<u8>> = ImageBuffer::from_fn(3000, 2400, |_, _| Rgb([rng.u8(..), rng.u8(..), rng.u8(..)]));
        let mut v = Vec::new();
        DynamicImage::ImageRgb8(img).write_to(&mut Cursor::new(&mut v), ImageFormat::Png).unwrap();
        assert!(v.len() > HIGH.compress_over);
        let out = process(&v, Kind::Png, &HIGH).unwrap();
        assert!(out.bytes.len() <= 5 * 1024 * 1024);
        assert_eq!(out.kind, Kind::WebP);
    }

    #[test]
    fn over_the_cap_after_compression_is_over_cap() {
        // 雜訊圖：上限設得比任何壓縮結果都小
        let mut rng = fastrand::Rng::with_seed(11);
        let img: ImageBuffer<Rgb<u8>, Vec<u8>> = ImageBuffer::from_fn(800, 600, |_, _| Rgb([rng.u8(..), rng.u8(..), rng.u8(..)]));
        let mut v = Vec::new();
        DynamicImage::ImageRgb8(img).write_to(&mut Cursor::new(&mut v), ImageFormat::Png).unwrap();
        let tiny = Profile { max_bytes: Some(1024), ..STANDARD };
        let Err(err) = process(&v, Kind::Png, &tiny) else { panic!("應該超過上限") };
        assert!(err.downcast_ref::<OverCap>().is_some(), "{err}");
        // 原檔很大但壓縮後在上限內：照樣備份
        let roomy = Profile { max_bytes: Some(v.len() / 2), ..STANDARD };
        assert!(process(&v, Kind::Png, &roomy).unwrap().bytes.len() <= v.len() / 2);
    }

    #[test]
    fn rejects_large_gif_canvas_before_frames() {
        let mut data = Vec::new();
        {
            let mut enc = image::codecs::gif::GifEncoder::new(&mut data);
            for _ in 0..2 {
                enc.encode_frame(image::Frame::new(image::RgbaImage::new(1, 1))).unwrap();
            }
        }
        assert!(is_animated_gif(&data).unwrap());
        let truncated = &data[..data.len() - 4];
        let mut frames = image::codecs::gif::GifDecoder::new(Cursor::new(truncated)).unwrap().into_frames();
        assert!(frames.next().unwrap().is_ok());
        assert!(frames.next().unwrap().is_err());
        drop(frames);
        let out = process(truncated, Kind::Gif, &Profile { compress_over: 0, ..STANDARD }).unwrap();
        assert_eq!(out.bytes, truncated);
        for edge in [12000u16, 20000] {
            data[6..8].copy_from_slice(&edge.to_le_bytes());
            data[8..10].copy_from_slice(&edge.to_le_bytes());
            assert!(is_animated_gif(&data).unwrap_err().to_string().contains("畫布"));
        }
    }

    #[test]
    fn animated_gif_shrinks_to_640() {
        use image::codecs::gif::{GifEncoder, Repeat};
        use image::{Delay, Frame, RgbaImage};
        let mut v = Vec::new();
        {
            let mut enc = GifEncoder::new(&mut v);
            enc.set_repeat(Repeat::Infinite).unwrap();
            for k in 0..3u8 {
                let img = RgbaImage::from_fn(800, 600, |x, y| image::Rgba([(x as u8).wrapping_add(k * 40), y as u8, k * 80, 255]));
                enc.encode_frame(Frame::from_parts(img, 0, 0, Delay::from_numer_denom_ms(100, 1))).unwrap();
            }
        }
        let out = process(&v, Kind::Gif, &STANDARD).unwrap();
        assert_eq!(out.kind, Kind::WebP);
        assert_eq!((out.width, out.height), (640, 480));
        assert!(webp_animated(&out.bytes));
    }

    #[test]
    fn small_jpeg_also_converted() {
        // 新規格：小圖也轉 WebP（變大才保留原檔）
        let mut rng = fastrand::Rng::with_seed(3);
        let img: ImageBuffer<Rgb<u8>, Vec<u8>> = ImageBuffer::from_fn(400, 300, |x, y| Rgb([(x / 3) as u8, (y / 2) as u8, rng.u8(0..40)]));
        let mut v = Vec::new();
        DynamicImage::ImageRgb8(img).write_to(&mut Cursor::new(&mut v), ImageFormat::Jpeg).unwrap();
        let out = process(&v, Kind::Jpeg, &STANDARD).unwrap();
        assert!(out.bytes.len() <= v.len());
        if out.compressed {
            assert_eq!(out.kind, Kind::WebP);
        }
    }

    #[test]
    fn sniffing() {
        assert!(matches!(sniff(b"\0\0\0\x18ftypmp42...."), Sniffed::Video));
        assert!(matches!(sniff(b"<html>"), Sniffed::Other));
        assert!(matches!(sniff(b"GIF89a......"), Sniffed::Image(Kind::Gif)));
    }
}

// ---------- 近似重複判斷用的指紋 ----------

pub struct Fingerprint {
    pub dhash: u64,
    /// 32×32 灰階
    pub thumb: Vec<u8>,
    pub animated: bool,
}

fn webp_animated(b: &[u8]) -> bool {
    b.len() > 21 && &b[12..16] == b"VP8X" && b[20] & 0x02 != 0
}

fn luma(bytes: &[u8], kind: Kind) -> Result<image::GrayImage> {
    let dec = reader(bytes, kind).into_decoder()?;
    Ok(DynamicImage::from_decoder(dec)?.to_luma8())
}

/// CPU 密集，請在 spawn_blocking 裡呼叫。
pub fn fingerprint(bytes: &[u8], kind: Kind) -> Result<Fingerprint> {
    let animated = match kind {
        Kind::Gif => is_animated_gif(bytes)?,
        Kind::WebP => webp_animated(bytes),
        _ => false,
    };
    let g = luma(bytes, kind)?;
    let small = image::imageops::resize(&g, 9, 8, image::imageops::FilterType::Lanczos3);
    let mut dhash: u64 = 0;
    for y in 0..8 {
        for x in 0..8 {
            dhash = (dhash << 1) | u64::from(small.get_pixel(x, y)[0] > small.get_pixel(x + 1, y)[0]);
        }
    }
    let thumb = image::imageops::resize(&g, 32, 32, image::imageops::FilterType::Lanczos3).into_raw();
    Ok(Fingerprint { dhash, thumb, animated })
}

/// 兩張縮圖的平均絕對差（0–255）
pub fn thumb_diff(a: &[u8], b: &[u8]) -> f64 {
    if a.len() != b.len() || a.is_empty() {
        return f64::MAX;
    }
    a.iter().zip(b).map(|(x, y)| (i32::from(*x) - i32::from(*y)).unsigned_abs() as u64).sum::<u64>() as f64 / a.len() as f64
}

/// 全圖逐區塊比對：兩張縮到同樣大小（長邊最多 512），回傳 8×8 區塊平均差的最大值。
/// 重新編碼只會造成到處都有的小雜訊；換了幾個字的圖會在某些區塊差很多。
pub fn block_diff(a: &[u8], ak: Kind, b: &[u8], bk: Kind) -> Result<f64> {
    let (ga, gb) = (luma(a, ak)?, luma(b, bk)?);
    let (w, h) = (ga.width().min(gb.width()), ga.height().min(gb.height()));
    let s = if w.max(h) > 512 { 512.0 / f64::from(w.max(h)) } else { 1.0 };
    let (tw, th) = (((f64::from(w) * s) as u32).max(8), ((f64::from(h) * s) as u32).max(8));
    let f = image::imageops::FilterType::Triangle;
    let (ra, rb) = (image::imageops::resize(&ga, tw, th, f), image::imageops::resize(&gb, tw, th, f));
    const B: u32 = 8;
    let mut worst = 0.0f64;
    for by in (0..=th - B).step_by(B as usize) {
        for bx in (0..=tw - B).step_by(B as usize) {
            let mut t = 0u32;
            for y in by..by + B {
                for x in bx..bx + B {
                    t += (i32::from(ra.get_pixel(x, y)[0]) - i32::from(rb.get_pixel(x, y)[0])).unsigned_abs();
                }
            }
            worst = worst.max(f64::from(t) / f64::from(B * B));
        }
    }
    Ok(worst)
}

#[cfg(test)]
mod sheet_tests {
    use super::*;

    #[test]
    fn frame_sheet() {
        use image::codecs::gif::GifEncoder;
        let gif = |n: u8| {
            let mut b = Vec::new();
            {
                let mut e = GifEncoder::new(&mut b);
                for i in 0..n {
                    e.encode_frame(image::Frame::new(image::RgbaImage::from_pixel(60, 40, image::Rgba([i * 2, 200 - i, 9, 255])))).unwrap();
                }
            }
            b
        };
        assert!(sheet(&gif(1), Kind::Gif).unwrap().is_none());
        let (o, n) = sheet(&gif(2), Kind::Gif).unwrap().unwrap();
        assert_eq!((o.width, o.height, n), (800, 267, 2));
        // 長動圖：六格、3×2，最後一格取自後段
        let (o, n) = sheet(&gif(100), Kind::Gif).unwrap().unwrap();
        assert_eq!((o.width, o.height, n), (1200, 534, 6));
        let img = image::load_from_memory(&o.bytes).unwrap().to_rgb8();
        assert!(img.get_pixel(1000, 400)[0] > img.get_pixel(200, 100)[0] + 100);
        // 轉成動態 WebP 後一樣讀得到（編碼器會合併幾乎相同的格）
        let w = encode_animated_gif(&gif(9), 70.0, 480).unwrap();
        assert!(sheet(&w.bytes, Kind::WebP).unwrap().unwrap().1 >= 2);
    }
}

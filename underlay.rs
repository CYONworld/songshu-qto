//! 图片底图（beta.12）：PNG/JPG 图纸与扫描 PDF 提取图统一内嵌为
//! `UnderlayImage`（PNG base64），随 .gcsp 工程文件持久化，画布渲染时
//! 衬在矢量图元之下，供两点校准 + 描长/描面积手动量测。
//!
//! 坐标约定：`bounds` 为世界坐标 (min_x, min_y, max_x, max_y)，世界 y 向上；
//! 图片首行（顶边）对应 bounds.3（max_y），渲染时据此翻转（见 lib.rs
//! `draw_underlay`）。图片导入 bounds=(0,0,宽px,高px)（像素坐标系）；
//! 扫描 PDF bounds=(0,0,页宽pt,页高pt)；矢量 PDF 底图 bounds 为该页
//! mm 矩形且像素已预翻转以对齐既有 PDF 图元的 y 向下坐标（见 pdf.rs）。

use crate::{CadDocument, ImportDiagnostics, LayerSemantic, LayerStat, UnitSource};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Cursor;
use std::path::Path;

/// 底图图层名：显隐开关控制底图是否绘制，语义为不可计量。
pub const UNDERLAY_LAYER_NAME: &str = "图片底图";
/// 图片文件大小上限（字节），超限中文报错，避免工程文件被巨图撑爆。
pub const MAX_IMAGE_FILE_BYTES: u64 = 30 * 1024 * 1024;
/// 图片像素数上限（宽×高），超限中文报错（解码前先查尺寸防解压炸弹）。
pub const MAX_IMAGE_PIXELS: u64 = 80_000_000;

/// 内嵌底图：统一转 PNG 后 base64 存入工程文件。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UnderlayImage {
    /// PNG 文件字节的 base64（标准字母表、带填充）
    pub png_base64: String,
    pub width_px: u32,
    pub height_px: u32,
    /// 世界坐标范围 (min_x, min_y, max_x, max_y)，y 向上，
    /// 图片顶边对应 max_y、底边对应 min_y
    pub bounds: (f64, f64, f64, f64),
}

impl UnderlayImage {
    /// 解码出 PNG 字节（app 自行展示/另存时用）；base64 损坏时中文报错。
    pub fn png_bytes(&self) -> Result<Vec<u8>, String> {
        base64_decode(&self.png_base64)
    }
}

pub(crate) fn underlay_layer_stat() -> LayerStat {
    LayerStat {
        layer_name: UNDERLAY_LAYER_NAME.into(),
        entity_count: 1,
        visible: true,
        semantic: LayerSemantic::NonQuantifiable,
        ..Default::default()
    }
}

// ---------- base64（手写，避免为此引入新依赖） ----------

const B64_ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub(crate) fn base64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0] as u32,
            *chunk.get(1).unwrap_or(&0) as u32,
            *chunk.get(2).unwrap_or(&0) as u32,
        ];
        let n = (b[0] << 16) | (b[1] << 8) | b[2];
        out.push(B64_ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(B64_ALPHABET[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            B64_ALPHABET[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            B64_ALPHABET[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

pub(crate) fn base64_decode(s: &str) -> Result<Vec<u8>, String> {
    fn val(c: u8) -> Option<u32> {
        match c {
            b'A'..=b'Z' => Some((c - b'A') as u32),
            b'a'..=b'z' => Some((c - b'a' + 26) as u32),
            b'0'..=b'9' => Some((c - b'0' + 52) as u32),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let bytes: Vec<u8> = s.bytes().filter(|c| !c.is_ascii_whitespace()).collect();
    if bytes.len() % 4 == 1 {
        return Err("底图 base64 数据损坏（长度非法）".into());
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3 + 3);
    for chunk in bytes.chunks(4) {
        let pad = chunk.iter().filter(|&&c| c == b'=').count();
        if pad > 2 || (pad > 0 && chunk.len() < 4) {
            return Err("底图 base64 数据损坏（填充非法）".into());
        }
        let mut n: u32 = 0;
        for (i, &c) in chunk.iter().enumerate() {
            let v = if c == b'=' {
                0
            } else {
                val(c).ok_or("底图 base64 数据损坏（非法字符）")?
            };
            n |= v << (18 - 6 * i);
        }
        // 末组不足 4 字符（无填充写法）按已有字符数决定输出字节数
        let take = match (chunk.len(), pad) {
            (4, 0) => 3,
            (4, 1) => 2,
            (4, _) => 1,
            (3, _) => 2,
            (2, _) => 1,
            _ => 0,
        };
        for i in 0..take {
            out.push((n >> (16 - 8 * i)) as u8);
        }
    }
    Ok(out)
}

// ---------- 图片解码 / 转 PNG ----------

fn check_pixel_limit(width: u32, height: u32) -> Result<(), String> {
    let pixels = width as u64 * height as u64;
    if width == 0 || height == 0 {
        return Err("图片尺寸为 0，文件可能损坏".into());
    }
    if pixels > MAX_IMAGE_PIXELS {
        return Err(format!(
            "图片过大：{width}×{height} 共 {} 万像素，超过上限 {} 万像素；请缩小图片（建议长边 ≤8000px）后重试",
            pixels / 10_000,
            MAX_IMAGE_PIXELS / 10_000
        ));
    }
    Ok(())
}

/// DynamicImage 编码为 PNG base64，返回 (base64, 宽, 高)。
pub(crate) fn dynamic_to_png_base64(
    img: &image::DynamicImage,
) -> Result<(String, u32, u32), String> {
    let (w, h) = (img.width(), img.height());
    check_pixel_limit(w, h)?;
    let mut buf: Vec<u8> = Vec::new();
    img.write_to(&mut Cursor::new(&mut buf), image::ImageFormat::Png)
        .map_err(|e| format!("底图转 PNG 失败: {e}"))?;
    Ok((base64_encode(&buf), w, h))
}

fn apply_flip_rotate(
    img: image::DynamicImage,
    flip_vertical: bool,
    rotate_cw_deg: i32,
) -> image::DynamicImage {
    let img = if flip_vertical { img.flipv() } else { img };
    match rotate_cw_deg.rem_euclid(360) {
        90 => img.rotate90(),
        180 => img.rotate180(),
        270 => img.rotate270(),
        _ => img,
    }
}

/// 解码已编码图片字节（JPEG/PNG）并转 PNG base64。
/// `flip_vertical` 预翻转像素行（矢量 PDF 底图对齐 y 向下图元坐标用）；
/// `rotate_cw_deg` 为顺时针旋转角（扫描 PDF /Rotate 用）。
pub(crate) fn encoded_image_to_png_base64(
    bytes: &[u8],
    flip_vertical: bool,
    rotate_cw_deg: i32,
) -> Result<(String, u32, u32), String> {
    let reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| format!("图片格式识别失败: {e}"))?;
    let (w, h) = reader
        .into_dimensions()
        .map_err(|e| format!("图片尺寸读取失败（文件可能损坏）: {e}"))?;
    check_pixel_limit(w, h)?;
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| format!("图片格式识别失败: {e}"))?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(30_000);
    limits.max_image_height = Some(30_000);
    limits.max_alloc = Some(MAX_IMAGE_PIXELS * 4 + 64 * 1024 * 1024);
    reader.limits(limits);
    let img = reader
        .decode()
        .map_err(|e| format!("图片解码失败（文件可能损坏或格式不受支持）: {e}"))?;
    dynamic_to_png_base64(&apply_flip_rotate(img, flip_vertical, rotate_cw_deg))
}

/// 原始像素（每分量 8bit，行序自上而下）转 PNG base64。
/// components: 1=灰度 3=RGB 4=CMYK（PDF DeviceCMYK，0=无墨 255=满墨）。
pub(crate) fn raw_pixels_to_png_base64(
    width: u32,
    height: u32,
    components: usize,
    data: &[u8],
    flip_vertical: bool,
    rotate_cw_deg: i32,
) -> Result<(String, u32, u32), String> {
    check_pixel_limit(width, height)?;
    let need = width as usize * height as usize * components;
    if data.len() < need {
        return Err(format!(
            "图片像素数据不足：需要 {need} 字节，实际 {} 字节",
            data.len()
        ));
    }
    let data = &data[..need];
    let img = match components {
        1 => image::DynamicImage::ImageLuma8(
            image::ImageBuffer::from_raw(width, height, data.to_vec()).ok_or("灰度底图构建失败")?,
        ),
        3 => image::DynamicImage::ImageRgb8(
            image::ImageBuffer::from_raw(width, height, data.to_vec()).ok_or("RGB 底图构建失败")?,
        ),
        4 => {
            let mut rgb = Vec::with_capacity(width as usize * height as usize * 3);
            for px in data.chunks_exact(4) {
                let (c, m, y, k) = (px[0] as u32, px[1] as u32, px[2] as u32, px[3] as u32);
                rgb.push(((255 - c) * (255 - k) / 255) as u8);
                rgb.push(((255 - m) * (255 - k) / 255) as u8);
                rgb.push(((255 - y) * (255 - k) / 255) as u8);
            }
            image::DynamicImage::ImageRgb8(
                image::ImageBuffer::from_raw(width, height, rgb).ok_or("CMYK 底图构建失败")?,
            )
        }
        _ => return Err(format!("不支持的图片分量数 {components}")),
    };
    dynamic_to_png_base64(&apply_flip_rotate(img, flip_vertical, rotate_cw_deg))
}

// ---------- PNG/JPG 文件导入 ----------

/// 图片图纸导入（load_cad_file 的 .png/.jpg/.jpeg 分支）：
/// 解码校验后统一转 PNG 内嵌为底图，世界坐标即像素坐标
/// bounds=(0,0,宽,高)，scale 暂记 1.0、unit_label=未校准，
/// 须两点校准后才能描长/描面积量测；不做 OCR。
pub(crate) fn load_image_document(
    path: &Path,
    display_name: &str,
    sha: &str,
) -> Result<CadDocument, String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let format = match ext.as_str() {
        "png" => image::ImageFormat::Png,
        "jpg" | "jpeg" => image::ImageFormat::Jpeg,
        _ => return Err(format!("不支持的图片格式 .{ext}，仅支持 .png/.jpg/.jpeg")),
    };
    let file_len = std::fs::metadata(path)
        .map(|m| m.len())
        .map_err(|e| format!("读取图片文件失败: {e}"))?;
    if file_len > MAX_IMAGE_FILE_BYTES {
        return Err(format!(
            "图片文件过大：{:.1}MB，超过上限 {}MB；请压缩或缩小图片后重试",
            file_len as f64 / (1024.0 * 1024.0),
            MAX_IMAGE_FILE_BYTES / (1024 * 1024)
        ));
    }
    let bytes = std::fs::read(path).map_err(|e| format!("读取图片文件失败: {e}"))?;
    // 先只读尺寸校验像素上限，再完整解码，防巨图把内存撑爆
    let (w, h) = image::ImageReader::with_format(Cursor::new(&bytes), format)
        .into_dimensions()
        .map_err(|e| format!("图片解析失败（文件可能损坏，或扩展名与实际格式不符）: {e}"))?;
    check_pixel_limit(w, h)?;
    let mut reader = image::ImageReader::with_format(Cursor::new(&bytes), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(30_000);
    limits.max_image_height = Some(30_000);
    limits.max_alloc = Some(MAX_IMAGE_PIXELS * 4 + 64 * 1024 * 1024);
    reader.limits(limits);
    let img = reader
        .decode()
        .map_err(|e| format!("图片解码失败（文件可能损坏）: {e}"))?;
    let (png_base64, width_px, height_px) = dynamic_to_png_base64(&img)?;
    let bounds = (0.0, 0.0, width_px as f64, height_px as f64);
    let mut layers = BTreeMap::new();
    layers.insert(UNDERLAY_LAYER_NAME.to_string(), underlay_layer_stat());
    Ok(CadDocument {
        display_name: display_name.to_string(),
        source_sha256: sha.to_string(),
        primitives: Vec::new(),
        layers,
        bounds,
        view_bounds: Some(bounds),
        raw_entity_count: 1,
        diagnostics: ImportDiagnostics::default(),
        note: format!(
            "图片底图导入（{width_px}×{height_px} 像素）：无矢量几何、不做 OCR 自动识别；\
             请先两点校准（点选已知实际长度的两点）确定比例，再用描长/描面积手动量测。\
             校准前 scale=1.0（1 像素=1 米）仅为占位，勿直接算量。"
        ),
        scale: 1.0,
        unit_source: UnitSource::Inferred,
        unit_label: "未校准".into(),
        insunits_code: None,
        block_instances: Vec::new(),
        text_items: Vec::new(),
        underlay: Some(UnderlayImage {
            png_base64,
            width_px,
            height_px,
            bounds,
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_roundtrip_and_invalid() {
        for data in [
            &b""[..],
            b"f",
            b"fo",
            b"foo",
            b"foob",
            b"fooba",
            b"foobar",
            &[0u8, 255, 128, 1, 254][..],
        ] {
            assert_eq!(base64_decode(&base64_encode(data)).unwrap(), data);
        }
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64_decode("Zm9v\nYmFy").unwrap(), b"foobar");
        assert_eq!(base64_decode("Zg==").unwrap(), b"f");
        assert_eq!(base64_decode("Zg").unwrap(), b"f");
        assert!(base64_decode("Z").is_err());
        assert!(base64_decode("Zm9*").is_err());
        assert!(base64_decode("Z===").is_err());
    }
}

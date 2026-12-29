//! 矢量 PDF 导入（beta.6）：用 lopdf（纯 Rust）解析每页内容流的路径绘制操作，
//! 把直线/矩形/贝塞尔曲线（折线近似）转成与 DXF/DWG 相同的 CadPrimitive。
//!
//! 约定与限制：
//! - 坐标：PDF pt 转 mm（×25.4/72），y 按页高翻转（页顶为 y=0 向下为正，
//!   与纸面阅读方向一致）；多页纵向拼接合并（页间留 10mm 间隔）。
//! - PDF 没有真实图纸比例：scale 暂记 0.001（mm），unit_source=Inferred，
//!   note 明确提示须两点校准/手动比例后才能算量。
//! - 图层按「颜色+线宽」分组命名，如 PDF-红-0.50（线宽单位 pt，含 CTM 缩放）。
//! - 文字（Tj/TJ/'/"）提取内容+位置存入 CadDocument.text_items（图层「PDF文字」），
//!   不转几何；字符串尝试 UTF-16BE/UTF-8/Latin1 解码（子集字体无 ToUnicode 时
//!   可能为乱码，平法解析置信度会自然降低，需人工确认）。
//! - 页面 /Rotate（可继承，归一化 0/90/180/270）已处理：几何与文字变换到
//!   旋转后页面坐标；CropBox（无则 MediaBox）外几何裁掉（线段 Liang-Barsky、
//!   闭合多边形 Sutherland–Hodgman）。
//! - 裁剪路径（W/W*）、虚线、透明度、填充图案不处理。
//! - 无矢量路径但有图片（扫描件）：提取最大图片 XObject 作底图
//!   （`CadDocument.underlay`，bounds 为页面 pt 尺寸）直接返回，供
//!   两点校准 + 描量测（见 `calibrate_two_point`），不做假 OCR/矢量化；
//!   提取失败（CCITT/JBIG2/JPEG2000 等不支持编码）才返回可区分的
//!   `PdfImportError::ScannedPdf{pages, image_count}`。
//! - 矢量 PDF 若含大图片（≥20 万像素），同样提取作底图衬于矢量之下
//!   （bounds 为该页 mm 矩形，像素预翻转对齐图元 y 向下坐标）。

use crate::underlay::{
    MAX_IMAGE_PIXELS, UNDERLAY_LAYER_NAME, encoded_image_to_png_base64, raw_pixels_to_png_base64,
    underlay_layer_stat,
};
use crate::{
    CadDocument, CadPrimitive, CadTextItem, ClosedRegionItem, ImportDiagnostics, LayerStat,
    MAX_CAD_TEXT_ITEMS, UnderlayImage, UnitSource, calc_poly_metrics, classify_layer_semantic,
    points_bounds, polygon_centroid, robust_view_bounds,
};
use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Object, ObjectId};
use std::collections::BTreeMap;
use std::path::Path;

/// PDF pt -> mm
const PT_TO_MM: f64 = 25.4 / 72.0;
/// 单页内容流解压上限，防解压炸弹拖垮应用
const MAX_PAGE_CONTENT_BYTES: usize = 256 * 1024 * 1024;
/// Form XObject 嵌套上限（另有引用环检测）
const MAX_FORM_DEPTH: usize = 8;
/// 多页拼接的页间隔（mm）
const PAGE_GAP_MM: f64 = 10.0;

type Pt = (f64, f64);
type Rgb = (f64, f64, f64);

/// PDF 导入错误（可区分类型）：扫描件底图提取成功时直接返回带
/// `underlay` 的 CadDocument（两点校准 + 手动量测）；提取失败才返回
/// `ScannedPdf`，app 据此提示转 DXF/图片导入。其余错误按 `Other` 的
/// 中文消息提示用户。旧入口 `load_cad_file` 仍返回 String（即本类型的
/// Display 文本），新代码请用 `load_cad_file_typed`。
#[derive(Debug, Clone, PartialEq)]
pub enum PdfImportError {
    /// 扫描件/栅格图 PDF：无矢量路径、仅含图片，无法自动取量。
    /// `pages` 为页数，`image_count` 为图片 XObject 总数。
    ScannedPdf { pages: usize, image_count: usize },
    /// 其他导入失败（文件损坏、加密、空内容等），消息可直接展示。
    Other(String),
}

impl PdfImportError {
    pub fn is_scanned_pdf(&self) -> bool {
        matches!(self, Self::ScannedPdf { .. })
    }
}

impl std::fmt::Display for PdfImportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ScannedPdf { pages, image_count } => write!(
                f,
                "扫描PDF不支持自动取量：该 PDF 共 {pages} 页、无矢量路径、仅含 {image_count} 张图片\
                 （扫描件/栅格图）。可走手动校准量测（两点校准后在图上手动量测），\
                 或转DXF后导入（在 CAD 中描图/矢量化，或让出图方提供 DXF/DWG 原图）。"
            ),
            Self::Other(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for PdfImportError {}

impl From<String> for PdfImportError {
    fn from(msg: String) -> Self {
        Self::Other(msg)
    }
}

impl From<&str> for PdfImportError {
    fn from(msg: &str) -> Self {
        Self::Other(msg.to_string())
    }
}

/// 两点校准结果（图片/扫描图纸手动量测用）：在图上点选已知实际长度
/// 的两点后，像素距离与实际米数之比即全图比例。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TwoPointCalibration {
    /// 校准两点的像素距离
    pub pixel_distance: f64,
    /// 校准两点间的实际长度（米，用户输入）
    pub real_length_m: f64,
    /// 每像素对应的实际毫米数
    pub mm_per_px: f64,
    /// 每像素对应的实际米数；与 `CadDocument.scale` 语义一致
    /// （图纸坐标为像素时 length_m = 像素距离 × scale）
    pub scale: f64,
}

impl TwoPointCalibration {
    /// 像素距离换算实际长度（米）
    pub fn length_m(&self, pixel_distance: f64) -> f64 {
        pixel_distance * self.scale
    }
    /// 两像素点间实际距离（米）
    pub fn point_distance_m(&self, a: (f64, f64), b: (f64, f64)) -> f64 {
        self.length_m(((b.0 - a.0).powi(2) + (b.1 - a.1).powi(2)).sqrt())
    }
    /// 像素面积换算实际面积（平方米）
    pub fn area_m2(&self, pixel_area: f64) -> f64 {
        pixel_area * self.scale * self.scale
    }
}

/// 两点校准：`p1`/`p2` 为图上点选的像素坐标，`real_length_m` 为两点间
/// 已知实际长度（米，如轴线间距 3.6m）。两点重合、坐标非有限或实际
/// 长度 <=0 时返回 None（app 应提示重新点选/输入，不做猜测）。
pub fn calibrate_two_point(
    p1: (f64, f64),
    p2: (f64, f64),
    real_length_m: f64,
) -> Option<TwoPointCalibration> {
    if ![p1.0, p1.1, p2.0, p2.1].iter().all(|v| v.is_finite()) {
        return None;
    }
    let pixel_distance = ((p2.0 - p1.0).powi(2) + (p2.1 - p1.1).powi(2)).sqrt();
    calibrate_from_pixel_distance(pixel_distance, real_length_m)
}

/// 已知像素距离时的两点校准（同 `calibrate_two_point`，免传坐标）。
pub fn calibrate_from_pixel_distance(
    pixel_distance: f64,
    real_length_m: f64,
) -> Option<TwoPointCalibration> {
    if !pixel_distance.is_finite()
        || pixel_distance <= 1e-9
        || !real_length_m.is_finite()
        || real_length_m <= 0.0
    {
        return None;
    }
    let scale = real_length_m / pixel_distance;
    Some(TwoPointCalibration {
        pixel_distance,
        real_length_m,
        mm_per_px: scale * 1000.0,
        scale,
    })
}

/// 手动量测折线长度（米）：`pts` 为图上点选的像素坐标，
/// `closed=true` 时含末点回首点的闭合段。少于 2 点返回 0。
pub fn manual_measure_length_m(cal: &TwoPointCalibration, pts: &[(f64, f64)], closed: bool) -> f64 {
    if pts.len() < 2 {
        return 0.0;
    }
    let mut px: f64 = pts
        .windows(2)
        .map(|w| ((w[1].0 - w[0].0).powi(2) + (w[1].1 - w[0].1).powi(2)).sqrt())
        .sum();
    if closed {
        let (f, l) = (pts[0], pts[pts.len() - 1]);
        px += ((f.0 - l.0).powi(2) + (f.1 - l.1).powi(2)).sqrt();
    }
    cal.length_m(px)
}

/// 手动量测多边形面积（平方米，鞋带公式取绝对值，与点序方向无关）。
/// 少于 3 点返回 0。
pub fn manual_measure_area_m2(cal: &TwoPointCalibration, pts: &[(f64, f64)]) -> f64 {
    if pts.len() < 3 {
        return 0.0;
    }
    let mut s = 0.0;
    for i in 0..pts.len() {
        let (x1, y1) = pts[i];
        let (x2, y2) = pts[(i + 1) % pts.len()];
        s += x1 * y2 - x2 * y1;
    }
    cal.area_m2((s / 2.0).abs())
}

/// PDF 变换矩阵 [a b c d e f]：x' = a·x + c·y + e，y' = b·x + d·y + f
#[derive(Debug, Clone, Copy)]
struct Matrix {
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    e: f64,
    f: f64,
}

impl Matrix {
    const IDENTITY: Self = Self {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: 0.0,
        f: 0.0,
    };

    fn apply(&self, x: f64, y: f64) -> Pt {
        (
            self.a * x + self.c * y + self.e,
            self.b * x + self.d * y + self.f,
        )
    }

    /// cm 语义：在当前 CTM 之内再叠加 m，即新点先经 m、再经旧 CTM。
    fn concat_inner(&self, m: &Matrix) -> Matrix {
        Matrix {
            a: self.a * m.a + self.c * m.b,
            b: self.b * m.a + self.d * m.b,
            c: self.a * m.c + self.c * m.d,
            d: self.b * m.c + self.d * m.d,
            e: self.a * m.e + self.c * m.f + self.e,
            f: self.b * m.e + self.d * m.f + self.f,
        }
    }

    fn det(&self) -> f64 {
        self.a * self.d - self.b * self.c
    }
}

#[derive(Debug, Clone, Copy)]
struct GState {
    ctm: Matrix,
    stroke: Rgb,
    fill: Rgb,
    /// 线宽（当前用户空间单位，pt；绘制时按 CTM 缩放折算有效线宽）
    width: f64,
}

impl Default for GState {
    fn default() -> Self {
        Self {
            ctm: Matrix::IDENTITY,
            stroke: (0.0, 0.0, 0.0),
            fill: (0.0, 0.0, 0.0),
            width: 1.0,
        }
    }
}

#[derive(Debug, Clone)]
struct Subpath {
    /// 已变换到页面空间的点（pt）
    pts: Vec<Pt>,
    closed: bool,
}

/// 一条已绘制（描边和/或填充）的路径；填充+描边只生成一份几何，避免重复计量，
/// 颜色/线宽取描边侧，纯填充取填充色。
#[derive(Debug, Clone)]
struct PaintedPath {
    subpaths: Vec<Subpath>,
    stroke: bool,
    fill: bool,
    color: Rgb,
    /// 有效线宽（pt，已含 CTM 缩放）
    width_pt: f64,
}

/// 内容流解释器：一页（或一个 Form XObject）一份状态，绘制结果累积在自身字段。
struct Interp<'a> {
    doc: &'a Document,
    state: GState,
    stack: Vec<GState>,
    path: Vec<Subpath>,
    current: Option<Pt>,
    subpath_start: Option<Pt>,
    painted: Vec<PaintedPath>,
    image_count: usize,
    text_count: usize,
    /// 已提取文字（内容, 页面空间 pt 坐标），上限 MAX_CAD_TEXT_ITEMS
    texts: Vec<(String, Pt)>,
    /// 文本矩阵 / 行矩阵 / 行距 / 字号（文字定位用，近似）
    text_matrix: Matrix,
    text_line_matrix: Matrix,
    text_leading: f64,
    font_size: f64,
    unsupported_count: usize,
    form_stack: Vec<ObjectId>,
    form_depth: usize,
}

fn nums(operands: &[Object]) -> Option<Vec<f64>> {
    let mut out = Vec::with_capacity(operands.len());
    for o in operands {
        let v = o.as_float_f64().ok()?;
        if !v.is_finite() {
            return None;
        }
        out.push(v);
    }
    Some(out)
}

/// 取恰好 n 个数值操作数（路径/颜色/变换操作用），个数或类型不对返回 None 跳过该操作
fn nums_exact(operands: &[Object], n: usize) -> Option<Vec<f64>> {
    if operands.len() != n {
        return None;
    }
    nums(operands)
}

fn clamp01(v: f64) -> f64 {
    v.clamp(0.0, 1.0)
}

fn cmyk_to_rgb(c: f64, m: f64, y: f64, k: f64) -> Rgb {
    (
        (1.0 - clamp01(c)) * (1.0 - clamp01(k)),
        (1.0 - clamp01(m)) * (1.0 - clamp01(k)),
        (1.0 - clamp01(y)) * (1.0 - clamp01(k)),
    )
}

/// SCN/scn 等通用颜色操作：按数值操作数个数解释灰度/RGB/CMYK
/// （图案名等非数值操作数忽略；专色/ICC 色彩空间只近似，几何不受影响）。
fn generic_color(operands: &[Object]) -> Option<Rgb> {
    let v: Vec<f64> = operands
        .iter()
        .filter_map(|o| o.as_float_f64().ok())
        .filter(|x| x.is_finite())
        .collect();
    match v.len() {
        1 => Some((clamp01(v[0]), clamp01(v[0]), clamp01(v[0]))),
        3 => Some((clamp01(v[0]), clamp01(v[1]), clamp01(v[2]))),
        4 => Some(cmyk_to_rgb(v[0], v[1], v[2], v[3])),
        _ => None,
    }
}

/// 解引用（Reference 链，限深防环）
fn resolve<'a>(doc: &'a Document, obj: &'a Object) -> Option<&'a Object> {
    let mut cur = obj;
    for _ in 0..16 {
        match cur {
            Object::Reference(id) => cur = doc.get_object(*id).ok()?,
            _ => return Some(cur),
        }
    }
    None
}

fn dict_of<'a>(doc: &'a Document, obj: &'a Object) -> Option<&'a Dictionary> {
    match resolve(doc, obj)? {
        Object::Dictionary(d) => Some(d),
        Object::Stream(s) => Some(&s.dict),
        _ => None,
    }
}

/// 在资源字典链里查 /Category 下的具名对象（如 /XObject /Im1、/ExtGState /GS1）
fn lookup_resource<'a>(
    doc: &'a Document,
    resources: &[&'a Dictionary],
    category: &[u8],
    name: &[u8],
) -> Option<&'a Object> {
    for res in resources {
        if let Some(cat) = res.get(category).ok().and_then(|o| dict_of(doc, o)) {
            if let Ok(obj) = cat.get(name) {
                return Some(obj);
            }
        }
    }
    None
}

/// PDF 字符串字节解码：BOM/零字节分布判 UTF-16BE/LE，其次 UTF-8，最后 Latin1。
/// 无 ToUnicode 的子集字体编码不在此列（可能乱码，属已知限制）。
fn decode_pdf_string(bytes: &[u8]) -> String {
    let cleaned = |s: String| -> String {
        s.chars()
            .filter(|c| !c.is_control() || *c == ' ')
            .collect::<String>()
            .trim()
            .to_string()
    };
    if bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|p| u16::from_be_bytes([p[0], p[1]]))
            .collect();
        return cleaned(String::from_utf16_lossy(&units));
    }
    if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xFE {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|p| u16::from_le_bytes([p[0], p[1]]))
            .collect();
        return cleaned(String::from_utf16_lossy(&units));
    }
    if bytes.len() >= 4 && bytes.len() % 2 == 0 {
        let pairs = bytes.len() / 2;
        let be_zeros = bytes
            .chunks_exact(2)
            .filter(|p| p[0] == 0 && p[1] != 0)
            .count();
        let le_zeros = bytes
            .chunks_exact(2)
            .filter(|p| p[1] == 0 && p[0] != 0)
            .count();
        if be_zeros * 5 >= pairs * 3 {
            let units: Vec<u16> = bytes
                .chunks_exact(2)
                .map(|p| u16::from_be_bytes([p[0], p[1]]))
                .collect();
            return cleaned(String::from_utf16_lossy(&units));
        }
        if le_zeros * 5 >= pairs * 3 {
            let units: Vec<u16> = bytes
                .chunks_exact(2)
                .map(|p| u16::from_le_bytes([p[0], p[1]]))
                .collect();
            return cleaned(String::from_utf16_lossy(&units));
        }
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        return cleaned(s.to_string());
    }
    cleaned(bytes.iter().map(|b| *b as char).collect())
}

/// 从文字显示操作的操作数提取字符串：Tj/' 取字符串， " 取最后一个字符串，
/// TJ 数组拼接各字符串（大负字距调整视为词间空格）。
fn extract_show_text(operator: &str, operands: &[Object]) -> Option<String> {
    let as_text = |o: &Object| -> Option<String> {
        match o {
            Object::String(bytes, _) => Some(decode_pdf_string(bytes)),
            _ => None,
        }
    };
    match operator {
        "TJ" => {
            let arr = operands.first()?.as_array().ok()?;
            let mut out = String::new();
            for o in arr {
                match o {
                    Object::String(bytes, _) => out.push_str(&decode_pdf_string(bytes)),
                    _ => {
                        if let Ok(adj) = o.as_float_f64() {
                            if adj < -200.0 && !out.ends_with(' ') && !out.is_empty() {
                                out.push(' ');
                            }
                        }
                    }
                }
            }
            let out = out.trim().to_string();
            if out.is_empty() { None } else { Some(out) }
        }
        "\"" => operands
            .iter()
            .rev()
            .find_map(as_text)
            .filter(|s| !s.is_empty()),
        _ => operands.iter().find_map(as_text).filter(|s| !s.is_empty()),
    }
}

impl<'a> Interp<'a> {
    fn new(doc: &'a Document) -> Self {
        Self {
            doc,
            state: GState::default(),
            stack: Vec::new(),
            path: Vec::new(),
            current: None,
            subpath_start: None,
            painted: Vec::new(),
            image_count: 0,
            text_count: 0,
            texts: Vec::new(),
            text_matrix: Matrix::IDENTITY,
            text_line_matrix: Matrix::IDENTITY,
            text_leading: 0.0,
            font_size: 0.0,
            unsupported_count: 0,
            form_stack: Vec::new(),
            form_depth: 0,
        }
    }

    fn xform(&self, x: f64, y: f64) -> Pt {
        self.state.ctm.apply(x, y)
    }

    /// Td 语义（近似）：行矩阵原点按文本空间偏移 (tx, ty) 移动
    fn text_move(&mut self, tx: f64, ty: f64) {
        let (e, f) = self.text_line_matrix.apply(tx, ty);
        self.text_line_matrix.e = e;
        self.text_line_matrix.f = f;
        self.text_matrix = self.text_line_matrix;
    }

    /// 显示一段文字：记录内容与当前文本原点（页面空间 pt），并粗略推进原点
    fn show_text(&mut self, operator: &str, operands: &[Object]) {
        self.text_count += 1;
        let Some(text) = extract_show_text(operator, operands) else {
            return;
        };
        let pos = self.state.ctm.apply(self.text_matrix.e, self.text_matrix.f);
        if pos.0.is_finite() && pos.1.is_finite() && self.texts.len() < MAX_CAD_TEXT_ITEMS {
            self.texts.push((text.clone(), pos));
        }
        // 推进：字宽未知，按 0.5×字号/字符粗估（只影响同行后续文字的近似位置）
        if self.font_size > 0.0 {
            let dx = text.chars().count() as f64 * self.font_size * 0.5;
            let (e, f) = self.text_matrix.apply(dx, 0.0);
            self.text_matrix.e = e;
            self.text_matrix.f = f;
        }
    }

    fn push_pt(sub: &mut Subpath, p: Pt) {
        if let Some(&last) = sub.pts.last() {
            if (last.0 - p.0).abs() <= 1e-9 && (last.1 - p.1).abs() <= 1e-9 {
                return;
            }
        }
        sub.pts.push(p);
    }

    /// 保证有一个可续画的开放子路径（无当前子路径或已闭合时以当前点新起一条）
    fn ensure_subpath(&mut self) -> bool {
        let need_new = match self.path.last() {
            None => true,
            Some(s) => s.closed,
        };
        if need_new {
            let Some(cur) = self.current else {
                return false;
            };
            self.path.push(Subpath {
                pts: vec![cur],
                closed: false,
            });
            self.subpath_start = Some(cur);
        }
        true
    }

    fn move_to(&mut self, x: f64, y: f64) {
        let p = self.xform(x, y);
        self.path.push(Subpath {
            pts: vec![p],
            closed: false,
        });
        self.current = Some(p);
        self.subpath_start = Some(p);
    }

    fn line_to(&mut self, x: f64, y: f64) {
        let p = self.xform(x, y);
        if self.current.is_none() {
            self.move_to(x, y);
            return;
        }
        if self.ensure_subpath() {
            if let Some(sub) = self.path.last_mut() {
                Self::push_pt(sub, p);
            }
        }
        self.current = Some(p);
    }

    fn curve_to(&mut self, c1: Pt, c2: Pt, end: Pt) {
        // 控制点先变换到页面空间，再自适应细分（平坦度 0.2pt、深度上限、点数上限防爆）
        let Some(p0) = self.current else {
            self.move_to(end.0, end.1);
            return;
        };
        if !self.ensure_subpath() {
            return;
        }
        let p1 = self.xform(c1.0, c1.1);
        let p2 = self.xform(c2.0, c2.1);
        let p3 = self.xform(end.0, end.1);
        let mut pts: Vec<Pt> = Vec::new();
        let mut budget = 512usize;
        flatten_cubic(p0, p1, p2, p3, 0, &mut budget, &mut pts);
        if let Some(sub) = self.path.last_mut() {
            for p in pts {
                Self::push_pt(sub, p);
            }
        }
        self.current = Some(p3);
    }

    fn close_subpath(&mut self) {
        if let Some(sub) = self.path.last_mut() {
            if sub.pts.len() >= 2 {
                sub.closed = true;
            }
        }
        self.current = self.subpath_start;
    }

    /// 绘制当前路径：stroke/fill 决定是否生成几何；close_first 对应 s/b/b*。
    fn paint(&mut self, stroke: bool, fill: bool, close_first: bool) {
        if close_first {
            // s/b/b* 等价于 h 后绘制：只闭合当前（最后一条）子路径
            if let Some(sub) = self.path.last_mut() {
                if sub.pts.len() >= 2 {
                    sub.closed = true;
                }
            }
        }
        let subpaths = std::mem::take(&mut self.path);
        self.current = None;
        self.subpath_start = None;
        if !stroke && !fill {
            return; // n：结束路径不绘制（裁剪 W n 等）
        }
        if subpaths.iter().all(|s| s.pts.len() < 2) {
            return;
        }
        let color = if stroke {
            self.state.stroke
        } else {
            self.state.fill
        };
        let scale = self.state.ctm.det().abs().sqrt();
        let width_pt = if scale.is_finite() && scale > 0.0 {
            self.state.width * scale
        } else {
            self.state.width
        };
        self.painted.push(PaintedPath {
            subpaths,
            stroke,
            fill,
            color,
            width_pt,
        });
    }

    fn do_xobject(&mut self, name: &[u8], resources: &[&'a Dictionary]) {
        let Some(obj) = lookup_resource(self.doc, resources, b"XObject", name) else {
            self.unsupported_count += 1;
            return;
        };
        let ref_id = match obj {
            Object::Reference(id) => Some(*id),
            _ => None,
        };
        let Some(Object::Stream(stream)) = resolve(self.doc, obj) else {
            self.unsupported_count += 1;
            return;
        };
        let subtype: Vec<u8> = stream
            .dict
            .get(b"Subtype")
            .ok()
            .and_then(|o| resolve(self.doc, o))
            .and_then(|o| o.as_name().ok())
            .map(|n| n.to_vec())
            .unwrap_or_default();
        match subtype.as_slice() {
            b"Image" => {
                // 图片（扫描件/栅格底图）：只计数，不产生几何
                self.image_count += 1;
            }
            b"Form" => {
                // Form XObject：递归解释其内容流（部分 CAD/排版软件把整图包在 Form 里）
                if self.form_depth >= MAX_FORM_DEPTH
                    || ref_id
                        .map(|id| self.form_stack.contains(&id))
                        .unwrap_or(false)
                {
                    self.unsupported_count += 1;
                    return;
                }
                let Ok(bytes) = stream.decompressed_content_with_limit(MAX_PAGE_CONTENT_BYTES)
                else {
                    self.unsupported_count += 1;
                    return;
                };
                let Ok(content) = Content::decode(&bytes) else {
                    self.unsupported_count += 1;
                    return;
                };
                let form_resources: Vec<&'a Dictionary> = stream
                    .dict
                    .get(b"Resources")
                    .ok()
                    .and_then(|o| dict_of(self.doc, o))
                    .map(|d| vec![d])
                    .unwrap_or_else(|| resources.to_vec());
                let matrix = stream
                    .dict
                    .get(b"Matrix")
                    .ok()
                    .and_then(|o| resolve(self.doc, o))
                    .and_then(|o| o.as_array().ok())
                    .and_then(|arr| {
                        let v: Vec<f64> = arr
                            .iter()
                            .filter_map(|o| resolve(self.doc, o))
                            .filter_map(|o| o.as_float_f64().ok())
                            .collect();
                        if v.len() == 6 && v.iter().all(|x| x.is_finite()) {
                            Some(Matrix {
                                a: v[0],
                                b: v[1],
                                c: v[2],
                                d: v[3],
                                e: v[4],
                                f: v[5],
                            })
                        } else {
                            None
                        }
                    });
                // Form 执行前后保存/恢复图形状态与未完成路径（规范要求）
                let saved_state = self.state;
                let saved_path = std::mem::take(&mut self.path);
                let saved_current = self.current.take();
                let saved_start = self.subpath_start.take();
                if let Some(m) = matrix {
                    self.state.ctm = self.state.ctm.concat_inner(&m);
                }
                if let Some(id) = ref_id {
                    self.form_stack.push(id);
                }
                self.form_depth += 1;
                self.run(&content.operations, &form_resources);
                self.form_depth -= 1;
                if ref_id.is_some() {
                    self.form_stack.pop();
                }
                self.state = saved_state;
                self.path = saved_path;
                self.current = saved_current;
                self.subpath_start = saved_start;
            }
            _ => {
                self.unsupported_count += 1;
            }
        }
    }

    fn run(&mut self, operations: &[Operation], resources: &[&'a Dictionary]) {
        for op in operations {
            let operands = &op.operands;
            match op.operator.as_str() {
                // ---- 图形状态 ----
                "q" => self.stack.push(self.state),
                "Q" => {
                    if let Some(s) = self.stack.pop() {
                        self.state = s;
                    }
                }
                "cm" => {
                    if let Some(v) = nums_exact(operands, 6) {
                        let m = Matrix {
                            a: v[0],
                            b: v[1],
                            c: v[2],
                            d: v[3],
                            e: v[4],
                            f: v[5],
                        };
                        self.state.ctm = self.state.ctm.concat_inner(&m);
                    }
                }
                "w" => {
                    if let Some(v) = nums_exact(operands, 1) {
                        if v[0] >= 0.0 {
                            self.state.width = v[0];
                        }
                    }
                }
                "gs" => {
                    // ExtGState 里的线宽 LW（部分生成器把线宽放这里而非 w 操作）
                    if let Some(name) = operands.first().and_then(|o| o.as_name().ok()) {
                        if let Some(gs) = lookup_resource(self.doc, resources, b"ExtGState", name)
                            .and_then(|o| dict_of(self.doc, o))
                        {
                            if let Some(lw) = gs
                                .get(b"LW")
                                .ok()
                                .and_then(|o| resolve(self.doc, o))
                                .and_then(|o| o.as_float_f64().ok())
                            {
                                if lw.is_finite() && lw >= 0.0 {
                                    self.state.width = lw;
                                }
                            }
                        }
                    }
                }
                // ---- 颜色（描边大写 / 填充小写）----
                "RG" => {
                    if let Some(v) = nums_exact(operands, 3) {
                        self.state.stroke = (clamp01(v[0]), clamp01(v[1]), clamp01(v[2]));
                    }
                }
                "rg" => {
                    if let Some(v) = nums_exact(operands, 3) {
                        self.state.fill = (clamp01(v[0]), clamp01(v[1]), clamp01(v[2]));
                    }
                }
                "G" => {
                    if let Some(v) = nums_exact(operands, 1) {
                        let g = clamp01(v[0]);
                        self.state.stroke = (g, g, g);
                    }
                }
                "g" => {
                    if let Some(v) = nums_exact(operands, 1) {
                        let g = clamp01(v[0]);
                        self.state.fill = (g, g, g);
                    }
                }
                "K" => {
                    if let Some(v) = nums_exact(operands, 4) {
                        self.state.stroke = cmyk_to_rgb(v[0], v[1], v[2], v[3]);
                    }
                }
                "k" => {
                    if let Some(v) = nums_exact(operands, 4) {
                        self.state.fill = cmyk_to_rgb(v[0], v[1], v[2], v[3]);
                    }
                }
                "SC" | "SCN" => {
                    if let Some(c) = generic_color(operands) {
                        self.state.stroke = c;
                    }
                }
                "sc" | "scn" => {
                    if let Some(c) = generic_color(operands) {
                        self.state.fill = c;
                    }
                }
                // ---- 路径构造 ----
                "m" => {
                    if let Some(v) = nums_exact(operands, 2) {
                        self.move_to(v[0], v[1]);
                    }
                }
                "l" => {
                    if let Some(v) = nums_exact(operands, 2) {
                        self.line_to(v[0], v[1]);
                    }
                }
                "c" => {
                    if let Some(v) = nums_exact(operands, 6) {
                        self.curve_to((v[0], v[1]), (v[2], v[3]), (v[4], v[5]));
                    }
                }
                "v" => {
                    // 第一控制点 = 当前点（用户空间坐标需反变换，改用页面空间直算）
                    if let Some(v) = nums_exact(operands, 4) {
                        if let Some(cur) = self.current {
                            let p2 = self.xform(v[0], v[1]);
                            let p3 = self.xform(v[2], v[3]);
                            if self.ensure_subpath() {
                                let mut pts = Vec::new();
                                let mut budget = 512usize;
                                flatten_cubic(cur, cur, p2, p3, 0, &mut budget, &mut pts);
                                if let Some(sub) = self.path.last_mut() {
                                    for p in pts {
                                        Self::push_pt(sub, p);
                                    }
                                }
                            }
                            self.current = Some(p3);
                        } else {
                            self.move_to(v[2], v[3]);
                        }
                    }
                }
                "y" => {
                    // 第二控制点 = 终点
                    if let Some(v) = nums_exact(operands, 4) {
                        self.curve_to((v[0], v[1]), (v[2], v[3]), (v[2], v[3]));
                    }
                }
                "re" => {
                    if let Some(v) = nums_exact(operands, 4) {
                        let (x, y, w, h) = (v[0], v[1], v[2], v[3]);
                        let corners = [
                            self.xform(x, y),
                            self.xform(x + w, y),
                            self.xform(x + w, y + h),
                            self.xform(x, y + h),
                        ];
                        self.path.push(Subpath {
                            pts: corners.to_vec(),
                            closed: true,
                        });
                        self.current = Some(corners[0]);
                        self.subpath_start = Some(corners[0]);
                    }
                }
                "h" => self.close_subpath(),
                // ---- 路径绘制 ----
                "S" => self.paint(true, false, false),
                "s" => self.paint(true, false, true),
                "f" | "F" | "f*" => self.paint(false, true, false),
                "B" | "B*" => self.paint(true, true, false),
                "b" | "b*" => self.paint(true, true, true),
                "n" => self.paint(false, false, false),
                // ---- XObject / 内联图片 / 文字 / 其他 ----
                "Do" => {
                    if let Some(name) = operands.first().and_then(|o| o.as_name().ok()) {
                        let name = name.to_vec();
                        self.do_xobject(&name, resources);
                    }
                }
                "BI" => {
                    // 内联图片（lopdf 把 BI..ID..EI 解成一个 BI 操作）
                    self.image_count += 1;
                }
                // ---- 文字状态与显示（内容+位置提取，不转几何）----
                "BT" => {
                    self.text_matrix = Matrix::IDENTITY;
                    self.text_line_matrix = Matrix::IDENTITY;
                }
                "Td" => {
                    if let Some(v) = nums_exact(operands, 2) {
                        self.text_move(v[0], v[1]);
                    }
                }
                "TD" => {
                    if let Some(v) = nums_exact(operands, 2) {
                        self.text_leading = -v[1];
                        self.text_move(v[0], v[1]);
                    }
                }
                "Tm" => {
                    if let Some(v) = nums_exact(operands, 6) {
                        let m = Matrix {
                            a: v[0],
                            b: v[1],
                            c: v[2],
                            d: v[3],
                            e: v[4],
                            f: v[5],
                        };
                        self.text_matrix = m;
                        self.text_line_matrix = m;
                    }
                }
                "TL" => {
                    if let Some(v) = nums_exact(operands, 1) {
                        self.text_leading = v[0];
                    }
                }
                "T*" => {
                    let leading = self.text_leading;
                    self.text_move(0.0, -leading);
                }
                "Tf" => {
                    if let Some(size) = operands.get(1).and_then(|o| o.as_float_f64().ok()) {
                        if size.is_finite() && size > 0.0 {
                            self.font_size = size;
                        }
                    }
                }
                "Tj" | "TJ" => self.show_text(op.operator.as_str(), operands),
                "'" => {
                    let leading = self.text_leading;
                    self.text_move(0.0, -leading);
                    self.show_text(op.operator.as_str(), operands);
                }
                "\"" => {
                    let leading = self.text_leading;
                    self.text_move(0.0, -leading);
                    self.show_text(op.operator.as_str(), operands);
                }
                "sh" => {
                    self.unsupported_count += 1;
                }
                // W/W* 裁剪、d 虚线、J/j/M/i/ri、CS/cs 色彩空间、ET/Tc/Tw/Tz/Tr/Ts
                // 等状态操作：不产生几何，忽略
                _ => {}
            }
        }
    }
}

/// 三次贝塞尔自适应细分折线近似：控制点到弦的距离 < 0.2pt 或深度到顶时取终点。
fn flatten_cubic(
    p0: Pt,
    p1: Pt,
    p2: Pt,
    p3: Pt,
    depth: usize,
    budget: &mut usize,
    out: &mut Vec<Pt>,
) {
    if *budget == 0 {
        return;
    }
    let flat = |p: Pt| -> f64 {
        let (dx, dy) = (p3.0 - p0.0, p3.1 - p0.1);
        let len = (dx * dx + dy * dy).sqrt();
        if len <= 1e-12 {
            ((p.0 - p0.0).powi(2) + (p.1 - p0.1).powi(2)).sqrt()
        } else {
            ((p.0 - p0.0) * dy - (p.1 - p0.1) * dx).abs() / len
        }
    };
    if depth >= 12 || (flat(p1) <= 0.2 && flat(p2) <= 0.2) {
        *budget -= 1;
        out.push(p3);
        return;
    }
    let mid = |a: Pt, b: Pt| ((a.0 + b.0) * 0.5, (a.1 + b.1) * 0.5);
    let (a, b, c) = (mid(p0, p1), mid(p1, p2), mid(p2, p3));
    let (d, e) = (mid(a, b), mid(b, c));
    let m = mid(d, e);
    flatten_cubic(p0, a, d, m, depth + 1, budget, out);
    flatten_cubic(m, e, c, p3, depth + 1, budget, out);
}

/// 颜色中文名 + 是否纯色：纯主色只写名（如 红），其他颜色写「最近色名+十六进制」
/// 保证不同颜色不并入同一图层（如 红C00000、灰404040）。
fn color_label(rgb: Rgb) -> String {
    let q = |v: f64| (clamp01(v) * 255.0).round() as i32;
    let (r, g, b) = (q(rgb.0), q(rgb.1), q(rgb.2));
    const PURE: [((i32, i32, i32), &str); 8] = [
        ((0, 0, 0), "黑"),
        ((255, 255, 255), "白"),
        ((255, 0, 0), "红"),
        ((0, 255, 0), "绿"),
        ((0, 0, 255), "蓝"),
        ((255, 255, 0), "黄"),
        ((0, 255, 255), "青"),
        ((255, 0, 255), "品红"),
    ];
    for ((pr, pg, pb), name) in PURE {
        if (r, g, b) == (pr, pg, pb) {
            return name.to_string();
        }
    }
    const NAMED: [((i32, i32, i32), &str); 12] = [
        ((0, 0, 0), "黑"),
        ((255, 255, 255), "白"),
        ((255, 0, 0), "红"),
        ((0, 200, 0), "绿"),
        ((0, 0, 255), "蓝"),
        ((255, 255, 0), "黄"),
        ((0, 255, 255), "青"),
        ((255, 0, 255), "品红"),
        ((255, 128, 0), "橙"),
        ((128, 0, 200), "紫"),
        ((128, 128, 128), "灰"),
        ((140, 90, 40), "棕"),
    ];
    let nearest = NAMED
        .iter()
        .min_by_key(|((pr, pg, pb), _)| (r - pr).pow(2) + (g - pg).pow(2) + (b - pb).pow(2))
        .map(|(_, name)| *name)
        .unwrap_or("灰");
    format!("{nearest}{r:02X}{g:02X}{b:02X}")
}

/// 图层名：PDF-<颜色>-<线宽pt 两位小数>，如 PDF-红-0.50
fn layer_name(rgb: Rgb, width_pt: f64) -> String {
    let w = if width_pt.is_finite() && width_pt > 0.0 {
        width_pt
    } else {
        0.0
    };
    format!("PDF-{}-{w:.2}", color_label(rgb))
}

/// 颜色映射到 DXF ACI 近似色号（画布着色用）：1红 2黄 3绿 4青 5蓝 6品红 7黑/白 8灰
fn color_idx(rgb: Rgb) -> i16 {
    const ACI: [(i16, Rgb); 9] = [
        (1, (1.0, 0.0, 0.0)),
        (2, (1.0, 1.0, 0.0)),
        (3, (0.0, 1.0, 0.0)),
        (4, (0.0, 1.0, 1.0)),
        (5, (0.0, 0.0, 1.0)),
        (6, (1.0, 0.0, 1.0)),
        (7, (0.0, 0.0, 0.0)),
        (7, (1.0, 1.0, 1.0)),
        (8, (0.5, 0.5, 0.5)),
    ];
    ACI.iter()
        .min_by(|a, b| {
            let d = |c: Rgb| (rgb.0 - c.0).powi(2) + (rgb.1 - c.1).powi(2) + (rgb.2 - c.2).powi(2);
            d(a.1)
                .partial_cmp(&d(b.1))
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .map(|(idx, _)| *idx)
        .unwrap_or(7)
}

/// 页面盒与旋转：CropBox 优先、无则 MediaBox 兜底，/Rotate 归一化 0/90/180/270；
/// 三者均可从 Pages 祖先继承（各自独立取最近祖先的值）。
struct PageFrame {
    /// 有效页面盒 (x0, y0, x1, y1) pt（裁剪范围）
    rect: (f64, f64, f64, f64),
    rotate: i32,
    /// 是否有显式 CropBox（note 提示用）
    has_crop_box: bool,
}

fn inherited_page_frame(doc: &Document, page_id: ObjectId) -> Option<PageFrame> {
    let parse_box = |obj: &Object| -> Option<(f64, f64, f64, f64)> {
        let arr = resolve(doc, obj)?.as_array().ok()?;
        let v: Vec<f64> = arr
            .iter()
            .filter_map(|o| resolve(doc, o))
            .filter_map(|o| o.as_float_f64().ok())
            .collect();
        if v.len() == 4 && v.iter().all(|x| x.is_finite()) && v[2] > v[0] && v[3] > v[1] {
            Some((v[0], v[1], v[2], v[3]))
        } else {
            None
        }
    };
    let (mut crop, mut media, mut rotate) = (None, None, None);
    let mut cur_id = Some(page_id);
    for _ in 0..16 {
        let Some(id) = cur_id else { break };
        let Ok(dict) = doc.get_dictionary(id) else {
            break;
        };
        if crop.is_none() {
            crop = dict.get(b"CropBox").ok().and_then(|o| parse_box(o));
        }
        if media.is_none() {
            media = dict.get(b"MediaBox").ok().and_then(|o| parse_box(o));
        }
        if rotate.is_none() {
            rotate = dict
                .get(b"Rotate")
                .ok()
                .and_then(|o| resolve(doc, o))
                .and_then(|o| o.as_float_f64().ok())
                .filter(|v| v.is_finite());
        }
        cur_id = dict.get(b"Parent").ok().and_then(|o| o.as_reference().ok());
    }
    let rect = crop.or(media)?;
    // 归一化到 0/90/180/270（规范要求 90 的倍数，非倍数吸附到最近直角）
    let r = rotate.unwrap_or(0.0).rem_euclid(360.0);
    let rotate = (((r + 45.0) / 90.0).floor() as i32 * 90).rem_euclid(360);
    Some(PageFrame {
        rect,
        rotate,
        has_crop_box: crop.is_some(),
    })
}

impl PageFrame {
    /// 旋转后显示尺寸 (宽, 高) pt：90/270 时宽高互换
    fn display_size_pt(&self) -> (f64, f64) {
        let (w, h) = (self.rect.2 - self.rect.0, self.rect.3 - self.rect.1);
        if self.rotate == 90 || self.rotate == 270 {
            (h, w)
        } else {
            (w, h)
        }
    }

    /// 页面空间 pt -> 旋转后显示坐标 pt（原点左上、y 向下，与纸面阅读方向一致）。
    /// /Rotate 为顺时针旋转角。
    fn to_display_pt(&self, x: f64, y: f64) -> Pt {
        let (x0, y0, x1, y1) = self.rect;
        let (w, h) = (x1 - x0, y1 - y0);
        let (u, v) = (x - x0, y - y0); // u 向右、v 向上（自盒左下）
        match self.rotate {
            90 => (v, u),
            180 => (w - u, v),
            270 => (h - v, w - u),
            _ => (u, h - v),
        }
    }
}

/// Liang-Barsky 线段裁剪到矩形，完全在外返回 None
fn clip_segment(p: Pt, q: Pt, rect: (f64, f64, f64, f64)) -> Option<(Pt, Pt)> {
    let (xmin, ymin, xmax, ymax) = rect;
    let (dx, dy) = (q.0 - p.0, q.1 - p.1);
    let (mut t0, mut t1) = (0.0f64, 1.0f64);
    for (pp, qq) in [
        (-dx, p.0 - xmin),
        (dx, xmax - p.0),
        (-dy, p.1 - ymin),
        (dy, ymax - p.1),
    ] {
        if pp.abs() <= 1e-12 {
            if qq < 0.0 {
                return None;
            } // 与边平行且在外
        } else {
            let t = qq / pp;
            if pp < 0.0 {
                if t > t1 {
                    return None;
                }
                t0 = t0.max(t);
            } else {
                if t < t0 {
                    return None;
                }
                t1 = t1.min(t);
            }
        }
    }
    Some((
        (p.0 + t0 * dx, p.1 + t0 * dy),
        (p.0 + t1 * dx, p.1 + t1 * dy),
    ))
}

/// 开放折线按段裁剪：返回若干条保留的折线段（框外部分断开）
fn clip_open_polyline(pts: &[Pt], rect: (f64, f64, f64, f64)) -> Vec<Vec<Pt>> {
    let mut runs: Vec<Vec<Pt>> = Vec::new();
    let mut cur: Vec<Pt> = Vec::new();
    for w in pts.windows(2) {
        match clip_segment(w[0], w[1], rect) {
            Some((a, b)) => {
                let continues = cur
                    .last()
                    .map(|l: &Pt| (l.0 - a.0).abs() <= 1e-9 && (l.1 - a.1).abs() <= 1e-9)
                    .unwrap_or(false);
                if !continues {
                    if cur.len() >= 2 {
                        runs.push(std::mem::take(&mut cur));
                    } else {
                        cur.clear();
                    }
                    cur.push(a);
                }
                if cur
                    .last()
                    .map(|l| (l.0 - b.0).abs() > 1e-9 || (l.1 - b.1).abs() > 1e-9)
                    .unwrap_or(true)
                {
                    cur.push(b);
                }
            }
            None => {
                if cur.len() >= 2 {
                    runs.push(std::mem::take(&mut cur));
                } else {
                    cur.clear();
                }
            }
        }
    }
    if cur.len() >= 2 {
        runs.push(cur);
    }
    runs
}

/// Sutherland–Hodgman 多边形裁剪到矩形
fn clip_polygon(pts: &[Pt], rect: (f64, f64, f64, f64)) -> Vec<Pt> {
    let (xmin, ymin, xmax, ymax) = rect;
    // 四条裁剪边：(inside 判定, 求交)
    type Edge = (fn(Pt, f64) -> bool, fn(Pt, Pt, f64) -> Pt, f64);
    let edges: [Edge; 4] = [
        (
            |p, v| p.0 >= v,
            |a, b, v| {
                let t = if (b.0 - a.0).abs() > 1e-12 {
                    (v - a.0) / (b.0 - a.0)
                } else {
                    0.0
                };
                (v, a.1 + t * (b.1 - a.1))
            },
            xmin,
        ),
        (
            |p, v| p.0 <= v,
            |a, b, v| {
                let t = if (b.0 - a.0).abs() > 1e-12 {
                    (v - a.0) / (b.0 - a.0)
                } else {
                    0.0
                };
                (v, a.1 + t * (b.1 - a.1))
            },
            xmax,
        ),
        (
            |p, v| p.1 >= v,
            |a, b, v| {
                let t = if (b.1 - a.1).abs() > 1e-12 {
                    (v - a.1) / (b.1 - a.1)
                } else {
                    0.0
                };
                (a.0 + t * (b.0 - a.0), v)
            },
            ymin,
        ),
        (
            |p, v| p.1 <= v,
            |a, b, v| {
                let t = if (b.1 - a.1).abs() > 1e-12 {
                    (v - a.1) / (b.1 - a.1)
                } else {
                    0.0
                };
                (a.0 + t * (b.0 - a.0), v)
            },
            ymax,
        ),
    ];
    let mut poly: Vec<Pt> = pts.to_vec();
    for (inside, intersect, v) in edges {
        if poly.is_empty() {
            break;
        }
        let mut out: Vec<Pt> = Vec::with_capacity(poly.len() + 1);
        let mut prev = *poly.last().unwrap();
        let mut prev_in = inside(prev, v);
        for &cur in &poly {
            let cur_in = inside(cur, v);
            if cur_in {
                if !prev_in {
                    out.push(intersect(prev, cur, v));
                }
                out.push(cur);
            } else if prev_in {
                out.push(intersect(prev, cur, v));
            }
            prev = cur;
            prev_in = cur_in;
        }
        poly = out;
    }
    poly
}

fn page_resources<'a>(doc: &'a Document, page_id: ObjectId) -> Vec<&'a Dictionary> {
    let mut out: Vec<&'a Dictionary> = Vec::new();
    if let Ok((dict, ids)) = doc.get_page_resources(page_id) {
        if let Some(d) = dict {
            out.push(d);
        }
        for id in ids {
            if let Ok(obj) = doc.get_object(id) {
                if let Some(d) = dict_of(doc, obj) {
                    if !out.iter().any(|e| std::ptr::eq(*e, d)) {
                        out.push(d);
                    }
                }
            }
        }
    }
    out
}

/// 页面资源中的图片 XObject 候选（底图提取用）：记录所属页与页面框，
/// 以便提取后把 bounds 对齐到该页（扫描件 pt 尺寸 / 矢量 mm 矩形）。
struct ImageCandidate {
    page_idx: usize,
    object_id: ObjectId,
    width: u32,
    height: u32,
    /// 旋转后页面显示尺寸 pt（CropBox 优先、无则 MediaBox）
    display_size_pt: (f64, f64),
    /// 该页在多页纵向拼接中的 y 偏移（mm，与图元坐标一致）
    y_offset_mm: f64,
    rotate: i32,
}

impl ImageCandidate {
    fn area_px(&self) -> u64 {
        self.width as u64 * self.height as u64
    }
}

fn dict_i64(doc: &Document, dict: &Dictionary, keys: &[&[u8]]) -> Option<i64> {
    keys.iter().find_map(|k| {
        dict.get(k)
            .ok()
            .and_then(|o| resolve(doc, o))
            .and_then(|o| {
                o.as_i64()
                    .ok()
                    .or_else(|| o.as_float_f64().ok().map(|v| v as i64))
            })
    })
}

/// 收集一页资源字典里的图片 XObject（按对象 id 去重，同一图片跨页
/// 复用只记首次出现的页）。Form XObject 内部嵌套图片不收集。
fn collect_image_candidates(
    doc: &Document,
    resources: &[&Dictionary],
    page_idx: usize,
    frame: &PageFrame,
    y_offset_mm: f64,
    seen: &mut std::collections::HashSet<ObjectId>,
    out: &mut Vec<ImageCandidate>,
) {
    for res in resources {
        let Some(xobjects) = res.get(b"XObject").ok().and_then(|o| dict_of(doc, o)) else {
            continue;
        };
        for (_name, obj) in xobjects.iter() {
            let Ok(object_id) = obj.as_reference() else {
                continue;
            };
            if !seen.insert(object_id) {
                continue;
            }
            let Some(Object::Stream(stream)) = resolve(doc, obj) else {
                continue;
            };
            let is_image = stream
                .dict
                .get(b"Subtype")
                .ok()
                .and_then(|o| resolve(doc, o))
                .and_then(|o| o.as_name().ok())
                .map(|n| n == b"Image")
                .unwrap_or(false);
            if !is_image {
                continue;
            }
            let width = dict_i64(doc, &stream.dict, &[b"Width", b"W"]).unwrap_or(0);
            let height = dict_i64(doc, &stream.dict, &[b"Height", b"H"]).unwrap_or(0);
            if width <= 0 || height <= 0 {
                continue;
            }
            out.push(ImageCandidate {
                page_idx,
                object_id,
                width: width as u32,
                height: height as u32,
                display_size_pt: frame.display_size_pt(),
                y_offset_mm,
                rotate: frame.rotate,
            });
        }
    }
}

/// 图片 ColorSpace -> 分量数：DeviceRGB/CalRGB=3、DeviceGray/CalGray=1、
/// DeviceCMYK=4、ICCBased 按 /N（1/3/4，忽略 ICC 配置文件）。
/// Indexed/Lab/Separation/DeviceN 等不支持，返回 None（提取失败走兜底）。
fn image_color_components(doc: &Document, dict: &Dictionary) -> Option<usize> {
    let cs = resolve(
        doc,
        dict.get(b"ColorSpace").or_else(|_| dict.get(b"CS")).ok()?,
    )?;
    let name: Vec<u8> = match cs {
        Object::Name(n) => n.clone(),
        Object::Array(arr) => {
            let first = resolve(doc, arr.first()?)?;
            let n = first.as_name().ok()?.to_vec();
            if n == b"ICCBased" {
                let profile = dict_of(doc, arr.get(1)?)?;
                return match dict_i64(doc, profile, &[b"N"])? {
                    1 => Some(1),
                    3 => Some(3),
                    4 => Some(4),
                    _ => None,
                };
            }
            n
        }
        _ => return None,
    };
    match name.as_slice() {
        b"DeviceRGB" | b"RGB" | b"CalRGB" => Some(3),
        b"DeviceGray" | b"G" | b"CalGray" => Some(1),
        b"DeviceCMYK" | b"CMYK" => Some(4),
        _ => None,
    }
}

/// 提取一张图片 XObject 转 PNG base64，返回 (base64, 宽px, 高px)。
/// 支持：DCTDecode（JPEG 直通解码）、FlateDecode/无过滤/LZW/ASCII85/
/// RunLength 的原始像素（lopdf 解压已含 Predictor 还原；每分量 8bit，
/// DeviceRGB/DeviceGray/DeviceCMYK/ICCBased，含 /Decode 反相）。
/// CCITTFax/JBIG2/JPX(JPEG2000) 与 1/2/4/16bit 分量不支持，报错走兜底。
fn extract_candidate_png(
    doc: &Document,
    cand: &ImageCandidate,
    flip_vertical: bool,
    rotate_cw_deg: i32,
) -> Result<(String, u32, u32), String> {
    let obj = doc
        .get_object(cand.object_id)
        .map_err(|e| format!("图片对象读取失败: {e}"))?;
    let Some(Object::Stream(stream)) = resolve(doc, obj) else {
        return Err("图片对象不是流".into());
    };
    let dict = &stream.dict;
    let width = dict_i64(doc, dict, &[b"Width", b"W"]).unwrap_or(cand.width as i64);
    let height = dict_i64(doc, dict, &[b"Height", b"H"]).unwrap_or(cand.height as i64);
    if width <= 0 || height <= 0 {
        return Err("图片尺寸非法".into());
    }
    let (width, height) = (width as u32, height as u32);
    if width as u64 * height as u64 > MAX_IMAGE_PIXELS {
        return Err(format!(
            "PDF 内嵌图片过大：{width}×{height} 超过 {} 万像素上限",
            MAX_IMAGE_PIXELS / 10_000
        ));
    }
    // 过滤器链（名称或名称数组）
    let filters: Vec<Vec<u8>> = match dict.get(b"Filter").or_else(|_| dict.get(b"F")) {
        Ok(o) => match resolve(doc, o) {
            Some(Object::Name(n)) => vec![n.clone()],
            Some(Object::Array(arr)) => arr
                .iter()
                .filter_map(|o| resolve(doc, o))
                .filter_map(|o| o.as_name().ok().map(|n| n.to_vec()))
                .collect(),
            _ => Vec::new(),
        },
        Err(_) => Vec::new(),
    };
    let is_dct = |f: &[u8]| f == b"DCTDecode" || f == b"DCT";
    if filters.len() == 1 && is_dct(&filters[0]) {
        // JPEG 直通：流内容即 JPEG 字节
        return encoded_image_to_png_base64(&stream.content, flip_vertical, rotate_cw_deg);
    }
    if filters.iter().any(|f| {
        is_dct(f)
            || matches!(
                f.as_slice(),
                b"CCITTFaxDecode" | b"CCF" | b"JBIG2Decode" | b"JPXDecode"
            )
    }) {
        return Err("图片编码不受支持（CCITT/JBIG2/JPEG2000）".into());
    }
    let bpc = dict_i64(doc, dict, &[b"BitsPerComponent", b"BPC"]).unwrap_or(1);
    if bpc != 8 {
        return Err(format!("图片每分量 {bpc}bit 不受支持（仅 8bit）"));
    }
    let components = image_color_components(doc, dict)
        .ok_or("图片色彩空间不受支持（仅 DeviceRGB/DeviceGray/DeviceCMYK/ICCBased）")?;
    let need = width as usize * height as usize * components;
    // lopdf 解压含 Flate/LZW 的 Predictor 还原；上限防解压炸弹
    let limit = need
        .saturating_add(height as usize * 8 + 4096)
        .min((MAX_IMAGE_PIXELS * 4) as usize);
    let mut data = stream
        .decompressed_content_with_limit(limit)
        .map_err(|e| format!("图片流解压失败: {e}"))?;
    if data.len() < need {
        return Err(format!(
            "图片像素数据不足：需要 {need} 字节，实际 {} 字节",
            data.len()
        ));
    }
    data.truncate(need);
    // /Decode 反相（如 [1 0 1 0 1 0]，扫描件常见）：各分量对均为 (1,0) 时逐字节取反
    if let Ok(decode) = dict.get(b"Decode").or_else(|_| dict.get(b"D")) {
        if let Some(Object::Array(arr)) = resolve(doc, decode) {
            let vals: Vec<f64> = arr
                .iter()
                .filter_map(|o| resolve(doc, o))
                .filter_map(|o| o.as_float_f64().ok())
                .collect();
            if vals.len() >= components * 2
                && (0..components).all(|i| vals[2 * i] > 0.5 && vals[2 * i + 1] < 0.5)
            {
                for byte in data.iter_mut() {
                    *byte = 255 - *byte;
                }
            }
        }
    }
    raw_pixels_to_png_base64(
        width,
        height,
        components,
        &data,
        flip_vertical,
        rotate_cw_deg,
    )
}

/// 矢量 PDF 导入入口（load_cad_file / load_cad_file_typed 的 .pdf 分支）。
/// 扫描件提取最大图片作底图返回，提取失败才返回
/// `PdfImportError::ScannedPdf`，其余失败为 `Other(消息)`。
pub(crate) fn load_pdf_document(
    path: &Path,
    display_name: &str,
    sha: &str,
) -> Result<CadDocument, PdfImportError> {
    let doc = Document::load(path).map_err(|e| {
        format!(
            "PDF 解析失败：{e}（文件可能损坏或有打开密码；加密 PDF 请先解除密码，或转 DXF 后导入）"
        )
    })?;
    let pages = doc.get_pages();
    if pages.is_empty() {
        return Err("PDF 解析失败：未找到任何页面，请确认文件完整，或转 DXF 后导入".into());
    }
    let page_count = pages.len();

    let mut primitives: Vec<CadPrimitive> = Vec::new();
    let mut layers: BTreeMap<String, LayerStat> = BTreeMap::new();
    let mut diag = ImportDiagnostics::default();
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    );
    let mut y_offset_mm = 0.0f64;
    let mut image_total = 0usize;
    let mut image_candidates: Vec<ImageCandidate> = Vec::new();
    let mut seen_image_ids: std::collections::HashSet<ObjectId> = std::collections::HashSet::new();
    let mut text_items: Vec<CadTextItem> = Vec::new();
    let (mut any_rotate, mut any_crop_box, mut clipped_any) = (false, false, false);

    for (page_idx, (_page_no, page_id)) in pages.iter().enumerate() {
        let resources = page_resources(&doc, *page_id);
        let content_bytes = doc
            .get_page_content_with_limit(*page_id, MAX_PAGE_CONTENT_BYTES)
            .map_err(|e| format!("PDF 第 {} 页内容流解压失败：{e}", page_idx + 1))?;
        let operations = if content_bytes.is_empty() {
            Vec::new()
        } else {
            Content::decode(&content_bytes)
                .map_err(|e| {
                    format!(
                        "PDF 第 {} 页内容流解析失败：{e}（文件可能损坏或加密，请转 DXF 后导入）",
                        page_idx + 1
                    )
                })?
                .operations
        };
        let mut interp = Interp::new(&doc);
        interp.run(&operations, &resources);
        diag.text_count += interp.text_count;
        // 图片 XObject 计入 unsupported（不产生几何），note 中统一提示已忽略
        image_total += interp.image_count;
        diag.unsupported_count += interp.unsupported_count + interp.image_count;

        // 页面框：CropBox 优先、MediaBox 兜底，/Rotate 旋转到显示坐标；
        // 无页盒时用本页路径范围兜底（不旋转、不裁剪）
        let frame = match inherited_page_frame(&doc, *page_id) {
            Some(f) => f,
            None => {
                let (mut lo_x, mut lo_y, mut hi_x, mut hi_y) = (
                    f64::INFINITY,
                    f64::INFINITY,
                    f64::NEG_INFINITY,
                    f64::NEG_INFINITY,
                );
                for p in &interp.painted {
                    for sub in &p.subpaths {
                        for &(x, y) in &sub.pts {
                            lo_x = lo_x.min(x);
                            lo_y = lo_y.min(y);
                            hi_x = hi_x.max(x);
                            hi_y = hi_y.max(y);
                        }
                    }
                }
                let rect = if lo_x.is_finite() && hi_x > lo_x && hi_y > lo_y {
                    (lo_x, lo_y, hi_x, hi_y)
                } else {
                    (0.0, 0.0, 612.0, 792.0)
                };
                PageFrame {
                    rect,
                    rotate: 0,
                    has_crop_box: false,
                }
            }
        };
        if frame.rotate != 0 {
            any_rotate = true;
        }
        if frame.has_crop_box {
            any_crop_box = true;
        }
        let page_h_pt = frame.display_size_pt().1;
        collect_image_candidates(
            &doc,
            &resources,
            page_idx,
            &frame,
            y_offset_mm,
            &mut seen_image_ids,
            &mut image_candidates,
        );
        let to_mm = |x_pt: f64, y_pt: f64| -> Pt {
            let (dx, dy) = frame.to_display_pt(x_pt, y_pt);
            (dx * PT_TO_MM, y_offset_mm + dy * PT_TO_MM)
        };

        // 文字：同几何变换到旋转后页面坐标（mm），图层「PDF文字」
        for (text, (tx, ty)) in &interp.texts {
            if text_items.len() >= MAX_CAD_TEXT_ITEMS {
                break;
            }
            let (x, y) = to_mm(*tx, *ty);
            if x.is_finite() && y.is_finite() {
                text_items.push(CadTextItem {
                    layer: "PDF文字".into(),
                    text: text.clone(),
                    x,
                    y,
                    block_instance: None,
                });
            }
        }

        for painted in &interp.painted {
            let layer = layer_name(painted.color, painted.width_pt);
            let cidx = color_idx(painted.color);
            for sub in &painted.subpaths {
                // 先按页面框裁剪（页面空间 pt），再旋转/转 mm
                if sub.pts.iter().any(|&(x, y)| {
                    x < frame.rect.0 || x > frame.rect.2 || y < frame.rect.1 || y > frame.rect.3
                }) {
                    clipped_any = true;
                }
                let first_last_closed = sub.pts.len() >= 3 && {
                    let (f, l) = (sub.pts[0], sub.pts[sub.pts.len() - 1]);
                    (f.0 - l.0).abs() <= 1e-7 && (f.1 - l.1).abs() <= 1e-7
                };
                let is_closed_shape = sub.closed || painted.fill || first_last_closed;
                let pieces: Vec<(Vec<Pt>, bool)> = if is_closed_shape {
                    let mut poly = sub.pts.clone();
                    if first_last_closed {
                        poly.pop();
                    }
                    let clipped = clip_polygon(&poly, frame.rect);
                    if clipped.len() >= 3 {
                        vec![(clipped, true)]
                    } else {
                        Vec::new()
                    }
                } else {
                    clip_open_polyline(&sub.pts, frame.rect)
                        .into_iter()
                        .map(|run| (run, false))
                        .collect()
                };
                for (piece, piece_closed) in pieces {
                    let mut pts: Vec<Pt> = Vec::with_capacity(piece.len());
                    for &(x, y) in &piece {
                        let p = to_mm(x, y);
                        if !p.0.is_finite() || !p.1.is_finite() {
                            continue;
                        }
                        if let Some(&last) = pts.last() {
                            if (last.0 - p.0).abs() <= 1e-9 && (last.1 - p.1).abs() <= 1e-9 {
                                continue;
                            }
                        }
                        pts.push(p);
                    }
                    let mut closed = piece_closed;
                    if pts.len() >= 3 {
                        let (f, l) = (pts[0], pts[pts.len() - 1]);
                        if (f.0 - l.0).abs() <= 1e-7 && (f.1 - l.1).abs() <= 1e-7 {
                            pts.pop();
                            closed = true;
                        }
                    }
                    if pts.len() < 2 {
                        continue;
                    }
                    if closed && pts.len() < 3 && !painted.stroke {
                        continue; // 纯填充的退化路径无面积
                    }
                    let stat = layers.entry(layer.clone()).or_insert_with(|| LayerStat {
                        layer_name: layer.clone(),
                        visible: true,
                        ..Default::default()
                    });
                    stat.entity_count += 1;
                    for &(x, y) in &pts {
                        min_x = min_x.min(x);
                        min_y = min_y.min(y);
                        max_x = max_x.max(x);
                        max_y = max_y.max(y);
                    }
                    if closed && pts.len() >= 3 {
                        let (peri, area) = calc_poly_metrics(&pts, true);
                        stat.total_length_raw += peri;
                        if area > 1e-6 {
                            diag.closed_count += 1;
                            stat.closed_regions.push(ClosedRegionItem::new(
                                layer.clone(),
                                area,
                                peri,
                                polygon_centroid(&pts),
                                points_bounds(&pts),
                            ));
                        }
                        primitives.push(CadPrimitive::Polyline {
                            layer: layer.clone(),
                            pts,
                            closed: true,
                            color_idx: cidx,
                            block_instance: None,
                        });
                    } else if pts.len() == 2 {
                        let (x1, y1) = pts[0];
                        let (x2, y2) = pts[1];
                        stat.total_length_raw += ((x2 - x1).powi(2) + (y2 - y1).powi(2)).sqrt();
                        primitives.push(CadPrimitive::Line {
                            layer: layer.clone(),
                            x1,
                            y1,
                            x2,
                            y2,
                            color_idx: cidx,
                            block_instance: None,
                        });
                    } else {
                        let (peri, _) = calc_poly_metrics(&pts, false);
                        stat.total_length_raw += peri;
                        primitives.push(CadPrimitive::Polyline {
                            layer: layer.clone(),
                            pts,
                            closed: false,
                            color_idx: cidx,
                            block_instance: None,
                        });
                    }
                }
            }
        }
        if page_h_pt > 0.0 {
            y_offset_mm += page_h_pt * PT_TO_MM + PAGE_GAP_MM;
        }
    }

    if primitives.is_empty() {
        // 无矢量几何：扫描件（有图片）提取最大图片作底图直接返回，
        // 两点校准后描量测；提取失败才返回可区分的 ScannedPdf。
        // 空文件/仅文字为 Other，明确报错并指引转 DXF。
        if image_total > 0 || !image_candidates.is_empty() {
            let largest = image_candidates.iter().max_by_key(|c| c.area_px());
            if let Some(cand) = largest {
                let (page_w_pt, page_h_pt) = cand.display_size_pt;
                if let Ok((png_base64, width_px, height_px)) =
                    extract_candidate_png(&doc, cand, false, cand.rotate)
                {
                    let bounds = (0.0, 0.0, page_w_pt, page_h_pt);
                    // 单页未旋转时把 OCR 文字层坐标从 mm(y向下) 换回
                    // 底图 pt(y向上) 坐标，与 underlay.bounds 对齐
                    if page_count == 1 && cand.rotate == 0 {
                        for item in text_items.iter_mut() {
                            item.x /= PT_TO_MM;
                            item.y = page_h_pt - item.y / PT_TO_MM;
                        }
                    }
                    let mut layers: BTreeMap<String, LayerStat> = BTreeMap::new();
                    layers.insert(UNDERLAY_LAYER_NAME.to_string(), underlay_layer_stat());
                    if !text_items.is_empty() {
                        layers.insert(
                            "PDF文字".to_string(),
                            LayerStat {
                                layer_name: "PDF文字".into(),
                                entity_count: text_items.len(),
                                text_count: text_items.len(),
                                visible: true,
                                semantic: crate::LayerSemantic::NonQuantifiable,
                                ..Default::default()
                            },
                        );
                    }
                    diag.geometry_count = 0;
                    // 提取成功的这张图不再算「已忽略」
                    diag.unsupported_count = diag.unsupported_count.saturating_sub(1);
                    diag.ignored_layer_count = layers.len();
                    let mut note = format!(
                        "扫描 PDF 底图导入：共 {page_count} 页、无矢量路径，已提取最大图片\
                         （{width_px}×{height_px} 像素，第 {} 页）作为底图，bounds 为页面\
                         CropBox/MediaBox 尺寸（pt）。文字可转 PNG/JPG 底图后 OCR；请先两点校准\
                         （点选已知实际长度的两点）确定比例，再用描长/描面积手动量测。\
                         校准前 scale=1.0（1pt=1 米）仅为占位，勿直接算量。",
                        cand.page_idx + 1
                    );
                    if page_count > 1 {
                        note.push_str("其余页未导入，如需逐页量测请拆分 PDF 后分别导入。");
                    }
                    if !text_items.is_empty() {
                        note.push_str(&format!(
                            "另提取文字层 {} 条（图层「PDF文字」）。",
                            text_items.len()
                        ));
                    }
                    let raw_entity_count =
                        diag.text_count + image_total.max(image_candidates.len());
                    return Ok(CadDocument {
                        display_name: display_name.to_string(),
                        source_sha256: sha.to_string(),
                        primitives: Vec::new(),
                        layers,
                        bounds,
                        view_bounds: Some(bounds),
                        raw_entity_count,
                        diagnostics: diag,
                        note,
                        scale: 1.0,
                        unit_source: UnitSource::Inferred,
                        unit_label: "未校准".into(),
                        insunits_code: None,
                        block_instances: Vec::new(),
                        text_items,
                        underlay: Some(UnderlayImage {
                            png_base64,
                            width_px,
                            height_px,
                            bounds,
                        }),
                    });
                }
            }
            return Err(PdfImportError::ScannedPdf {
                pages: page_count,
                image_count: image_total.max(image_candidates.len()),
            });
        }
        return Err(
            "该 PDF 未找到矢量路径（空内容或仅文字），无法取量。若为扫描PDF不支持直接导入，\
             请转DXF后导入（或让出图方提供 DXF/DWG 原图）。"
                .into(),
        );
    }

    // 矢量 PDF 带大图片：提取作底图衬于矢量之下（不参与算量）。
    // 图元坐标为 mm 且 y 向下（自页顶），与 underlay 的 y 向上约定相反，
    // 故像素预翻转，使底图与图元在画布上对齐（同为既有 PDF 显示方向）。
    // 页面旋转时对齐关系复杂，跳过提取（图片按已忽略提示）。
    let mut underlay: Option<UnderlayImage> = None;
    let mut underlay_note = String::new();
    if let Some(cand) = image_candidates
        .iter()
        .filter(|c| c.area_px() >= 200_000 && c.rotate == 0)
        .max_by_key(|c| c.area_px())
    {
        let bounds = (
            0.0,
            cand.y_offset_mm,
            cand.display_size_pt.0 * PT_TO_MM,
            cand.y_offset_mm + cand.display_size_pt.1 * PT_TO_MM,
        );
        if let Ok((png_base64, width_px, height_px)) = extract_candidate_png(&doc, cand, true, 0) {
            underlay_note = format!(
                "栅格底图已提取（第 {} 页，{width_px}×{height_px} 像素）衬于矢量之下，\
                 图层「{UNDERLAY_LAYER_NAME}」可开关显隐，不参与算量。",
                cand.page_idx + 1
            );
            underlay = Some(UnderlayImage {
                png_base64,
                width_px,
                height_px,
                bounds,
            });
            diag.unsupported_count = diag.unsupported_count.saturating_sub(1);
            layers.insert(UNDERLAY_LAYER_NAME.to_string(), underlay_layer_stat());
        }
    }

    if !text_items.is_empty() {
        let stat = layers
            .entry("PDF文字".to_string())
            .or_insert_with(|| LayerStat {
                layer_name: "PDF文字".into(),
                visible: true,
                ..Default::default()
            });
        stat.entity_count += text_items.len();
        stat.text_count += text_items.len();
    }
    diag.geometry_count = primitives.len();
    for stat in layers.values_mut() {
        if stat.layer_name == UNDERLAY_LAYER_NAME {
            stat.semantic = crate::LayerSemantic::NonQuantifiable;
            diag.ignored_layer_count += 1;
            continue;
        }
        let blk_sum: usize = stat.block_counts.values().sum();
        stat.semantic = classify_layer_semantic(
            &stat.layer_name,
            stat.text_count,
            stat.total_length_raw,
            blk_sum,
        );
        if stat.semantic == crate::LayerSemantic::NonQuantifiable {
            diag.ignored_layer_count += 1;
        }
    }
    if !min_x.is_finite() || (max_x - min_x).abs() < 1e-6 {
        min_x = 0.0;
        min_y = 0.0;
        max_x = 1000.0;
        max_y = 1000.0;
    }
    let full_bounds = (min_x, min_y, max_x, max_y);
    let view_bounds = robust_view_bounds(&primitives, full_bounds);
    let raw_entity_count = primitives.len() + diag.text_count + diag.unsupported_count;

    let mut note = format!(
        "矢量 PDF 导入：共 {page_count} 页已合并（多页纵向拼接，页间留 {}mm 间隔）；\
         坐标按 PDF pt 转 mm（×25.4/72，y 翻转），图层按颜色+线宽分组。\
         注意：PDF 无真实比例，当前尺寸只是纸面尺寸，算量前需两点校准/手动比例确认后再算量。",
        PAGE_GAP_MM as i64
    );
    if any_rotate {
        note.push_str("页面 /Rotate 旋转已处理（几何与文字已变换到旋转后页面坐标）。");
    }
    if any_crop_box {
        note.push_str("CropBox 裁剪已处理（框外几何已裁掉）。");
    } else if clipped_any {
        note.push_str("页面框（MediaBox）外几何已裁掉。");
    }
    if !text_items.is_empty() {
        note.push_str(&format!(
            "提取文字 {} 条（图层「PDF文字」，可做平法标注解析；子集字体无编码映射时可能乱码）。",
            text_items.len()
        ));
    }
    if diag.unsupported_count > 0 {
        note.push_str(&format!(
            "另有 {} 个图片/不支持对象已忽略（栅格底图不参与算量）。",
            diag.unsupported_count
        ));
    }
    note.push_str(&underlay_note);

    Ok(CadDocument {
        display_name: display_name.to_string(),
        source_sha256: sha.to_string(),
        primitives,
        layers,
        bounds: full_bounds,
        view_bounds: Some(view_bounds),
        raw_entity_count,
        diagnostics: diag,
        note,
        // PDF 无真实比例：先按纸面 mm 记，来源推断，待两点校准/手动比例确认
        scale: 0.001,
        unit_source: UnitSource::Inferred,
        unit_label: "mm".into(),
        insunits_code: None,
        block_instances: Vec::new(),
        text_items,
        underlay,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::load_cad_file;

    /// 手写最小 PDF：按页给内容流（可选一张图片 XObject），算好 xref 偏移。
    /// 页盒固定 Letter 612×792pt。
    fn build_pdf(pages: &[(&str, bool)]) -> Vec<u8> {
        let pages: Vec<(&str, bool, &str)> = pages.iter().map(|(c, i)| (*c, *i, "")).collect();
        build_pdf_ex(&pages, "")
    }

    /// build_pdf_ex：每页可加页面字典条目（如 "/Rotate 90"、"/CropBox [..]"），
    /// pages_extra 加到 Pages 根节点（测继承）。
    fn build_pdf_ex(pages: &[(&str, bool, &str)], pages_extra: &str) -> Vec<u8> {
        // 对象编号：1=Catalog 2=Pages，其后每页 Page/Contents[/Image]
        let mut ids: Vec<(usize, usize, Option<usize>)> = Vec::new();
        let mut next = 3usize;
        for (_, has_image, _) in pages {
            let page_id = next;
            let content_id = next + 1;
            let image_id = if *has_image { Some(next + 2) } else { None };
            next += if *has_image { 3 } else { 2 };
            ids.push((page_id, content_id, image_id));
        }
        let kids: Vec<String> = ids.iter().map(|(p, _, _)| format!("{p} 0 R")).collect();
        let mut objects: BTreeMap<usize, Vec<u8>> = BTreeMap::new();
        objects.insert(1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
        objects.insert(
            2,
            format!(
                "<< /Type /Pages /Kids [{}] /Count {} {} >>",
                kids.join(" "),
                pages.len(),
                pages_extra
            )
            .into_bytes(),
        );
        for (i, (content, _, page_extra)) in pages.iter().enumerate() {
            let (page_id, content_id, image_id) = ids[i];
            let resources = match image_id {
                Some(img) => format!("<< /XObject << /Im1 {img} 0 R >> >>"),
                None => "<< >>".to_string(),
            };
            objects.insert(
                page_id,
                format!(
                    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] {page_extra} \
                     /Resources {resources} /Contents {content_id} 0 R >>"
                )
                .into_bytes(),
            );
            let stream = format!(
                "<< /Length {} >>\nstream\n{}\nendstream",
                content.len(),
                content
            );
            objects.insert(content_id, stream.into_bytes());
            if let Some(img) = image_id {
                let mut body = b"<< /Type /XObject /Subtype /Image /Width 1 /Height 1 \
                    /ColorSpace /DeviceGray /BitsPerComponent 1 /Length 1 >>\nstream\n"
                    .to_vec();
                body.push(0u8);
                body.extend_from_slice(b"\nendstream");
                objects.insert(img, body);
            }
        }
        let mut out: Vec<u8> = b"%PDF-1.4\n".to_vec();
        let mut offsets: BTreeMap<usize, usize> = BTreeMap::new();
        for (id, body) in &objects {
            offsets.insert(*id, out.len());
            out.extend_from_slice(format!("{id} 0 obj\n").as_bytes());
            out.extend_from_slice(body);
            out.extend_from_slice(b"\nendobj\n");
        }
        let xref_at = out.len();
        let count = objects.keys().max().copied().unwrap_or(0) + 1;
        out.extend_from_slice(format!("xref\n0 {count}\n").as_bytes());
        out.extend_from_slice(b"0000000000 65535 f \n");
        for id in 1..count {
            out.extend_from_slice(format!("{:010} 00000 n \n", offsets[&id]).as_bytes());
        }
        out.extend_from_slice(
            format!("trailer\n<< /Size {count} /Root 1 0 R >>\nstartxref\n{xref_at}\n%%EOF\n")
                .as_bytes(),
        );
        out
    }

    fn write_temp_pdf(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(name);
        std::fs::write(&p, bytes).unwrap();
        p
    }

    #[test]
    fn pdf_vector_import_rect_line_curve_color() {
        // 红色矩形描边 + 蓝色直线 + 绿色填充贝塞尔 + q/cm 平移后的黑线 + 灰线/CMYK 线
        let content = concat!(
            "1 0 0 RG 0.5 w 72 72 144 72 re S\n",
            "0 0 1 RG 1 w 72 216 m 216 216 l S\n",
            "0 0.5 0 rg 2 w 72 288 m 144 360 216 360 288 288 c f\n",
            "q 1 0 0 1 72 0 cm 0 0 0 RG 0.25 w 0 432 m 72 432 l S Q\n",
            "0.5 G 72 504 m 216 504 l S\n",
            "0 1 1 0 K 72 576 m 216 576 l S\n",
        );
        let path = write_temp_pdf("gcsp_pdf_vector_test.pdf", &build_pdf(&[(content, false)]));
        let doc = load_cad_file(&path).expect("load vector pdf");
        let _ = std::fs::remove_file(&path);

        assert_eq!(doc.scale, 0.001);
        assert_eq!(doc.unit_label, "mm");
        assert_eq!(doc.unit_source, UnitSource::Inferred);
        assert!(doc.note.contains("1 页"), "{}", doc.note);
        assert!(doc.note.contains("PDF 无真实比例"), "{}", doc.note);
        assert!(doc.note.contains("两点校准"), "{}", doc.note);
        // 6 条路径 -> 6 个图元（矩形/曲线为闭合多段线，其余为直线）
        assert_eq!(doc.primitives.len(), 6, "{:?}", doc.primitives);
        assert_eq!(doc.diagnostics.geometry_count, 6);
        assert_eq!(doc.diagnostics.closed_count, 2);
        // 图层按颜色+线宽分组
        assert!(
            doc.layers.contains_key("PDF-红-0.50"),
            "{:?}",
            doc.layers.keys().collect::<Vec<_>>()
        );
        assert!(doc.layers.contains_key("PDF-蓝-1.00"));
        assert!(doc.layers.contains_key("PDF-黑-0.25"));
        assert!(
            doc.layers.keys().any(|k| k.starts_with("PDF-灰")),
            "{:?}",
            doc.layers.keys().collect::<Vec<_>>()
        );
        assert!(
            doc.layers.keys().any(|k| k.starts_with("PDF-红")),
            "CMYK 红应归红色系"
        );

        // 红色矩形：72..216pt × 72..144pt -> x 25.4..76.2mm，
        // y 翻转后 (792-144)*25.4/72=228.6 .. (792-72)*25.4/72=254.0mm，面积 50.8*25.4
        let rect_layer = &doc.layers["PDF-红-0.50"];
        assert_eq!(rect_layer.closed_regions.len(), 1);
        let region = &rect_layer.closed_regions[0];
        assert!((region.area_raw - 50.8 * 25.4).abs() < 1e-6, "{region:?}");
        assert!(
            (region.bounds.0 - 25.4).abs() < 1e-9 && (region.bounds.2 - 76.2).abs() < 1e-9,
            "{region:?}"
        );
        assert!(
            (region.bounds.1 - 228.6).abs() < 1e-9 && (region.bounds.3 - 254.0).abs() < 1e-9,
            "{region:?}"
        );

        // 贝塞尔填充曲线：折线近似点数 > 4 且闭合
        let curve = doc
            .primitives
            .iter()
            .find_map(|p| match p {
                CadPrimitive::Polyline {
                    layer,
                    pts,
                    closed: true,
                    ..
                } if layer.starts_with("PDF-绿") => Some(pts),
                _ => None,
            })
            .expect("green curve polyline");
        assert!(curve.len() > 4, "curve pts={}", curve.len());

        // cm 平移后的黑线：x 72..144pt -> 25.4..50.8mm
        let black = doc
            .primitives
            .iter()
            .find_map(|p| match p {
                CadPrimitive::Line { layer, x1, x2, .. } if layer == "PDF-黑-0.25" => {
                    Some((*x1, *x2))
                }
                _ => None,
            })
            .expect("black line");
        assert!(
            (black.0 - 25.4).abs() < 1e-9 && (black.1 - 50.8).abs() < 1e-9,
            "{black:?}"
        );
    }

    #[test]
    fn pdf_multi_page_merged_with_note() {
        let line = "0 0 0 RG 1 w 72 72 m 216 72 l S\n";
        let path = write_temp_pdf(
            "gcsp_pdf_multipage_test.pdf",
            &build_pdf(&[(line, false), (line, false)]),
        );
        let doc = load_cad_file(&path).expect("load multipage pdf");
        let _ = std::fs::remove_file(&path);
        assert_eq!(doc.primitives.len(), 2);
        assert!(doc.note.contains("2 页"), "{}", doc.note);
        // 两页纵向拼接不重叠：第 2 页 y 比第 1 页大一个页高(279.4mm)+间隔
        let ys: Vec<f64> = doc
            .primitives
            .iter()
            .map(|p| match p {
                CadPrimitive::Line { y1, .. } => *y1,
                _ => panic!("expected line"),
            })
            .collect();
        assert!(
            (ys[1] - ys[0] - (279.4 + PAGE_GAP_MM)).abs() < 1e-9,
            "{ys:?}"
        );
    }

    #[test]
    fn pdf_scanned_image_only_and_empty_error() {
        // 扫描件但图片为 1bit 灰度（底图提取不支持）：兜底报错指引转 DXF
        let scanned = "q 612 0 0 792 0 0 cm /Im1 Do Q\n";
        let path = write_temp_pdf("gcsp_pdf_scanned_test.pdf", &build_pdf(&[(scanned, true)]));
        let err = load_cad_file(&path).expect_err("scanned pdf must error");
        let _ = std::fs::remove_file(&path);
        assert!(err.contains("扫描"), "{err}");
        assert!(err.contains("不支持"), "{err}");
        assert!(err.contains("DXF"), "{err}");

        // 空内容：同样明确报错
        let path = write_temp_pdf("gcsp_pdf_empty_test.pdf", &build_pdf(&[("q Q\n", false)]));
        let err = load_cad_file(&path).expect_err("empty pdf must error");
        let _ = std::fs::remove_file(&path);
        assert!(err.contains("矢量"), "{err}");
        assert!(err.contains("DXF"), "{err}");
    }

    #[test]
    fn pdf_scanned_typed_error_distinguishable() {
        use crate::load_cad_file_typed;
        // 2 页扫描件且底图提取失败（1bit 图片）：类型化入口返回 ScannedPdf
        let scanned = "q 612 0 0 792 0 0 cm /Im1 Do Q\n";
        let path = write_temp_pdf(
            "gcsp_pdf_scanned_typed_test.pdf",
            &build_pdf(&[(scanned, true), (scanned, true)]),
        );
        let err = load_cad_file_typed(&path).expect_err("scanned pdf must error");
        let _ = std::fs::remove_file(&path);
        assert_eq!(
            err,
            PdfImportError::ScannedPdf {
                pages: 2,
                image_count: 2
            }
        );
        assert!(err.is_scanned_pdf());
        let msg = err.to_string();
        assert!(
            msg.contains("扫描") && msg.contains("手动校准") && msg.contains("DXF"),
            "{msg}"
        );

        // 空内容不是扫描件：Other，且 is_scanned_pdf 为假
        let path = write_temp_pdf(
            "gcsp_pdf_empty_typed_test.pdf",
            &build_pdf(&[("q Q\n", false)]),
        );
        let err = load_cad_file_typed(&path).expect_err("empty pdf must error");
        let _ = std::fs::remove_file(&path);
        assert!(matches!(err, PdfImportError::Other(_)), "{err:?}");
        assert!(!err.is_scanned_pdf());
    }

    #[test]
    fn two_point_calibration_and_manual_measure() {
        // 图上两点相距 720px（3-4-5 三角形 432/576），实际轴距 3.6m
        let cal = calibrate_two_point((100.0, 100.0), (532.0, 676.0), 3.6).unwrap();
        assert!((cal.pixel_distance - 720.0).abs() < 1e-9);
        assert!((cal.mm_per_px - 5.0).abs() < 1e-9, "{}", cal.mm_per_px);
        assert!((cal.scale - 0.005).abs() < 1e-12);
        // 200px = 1m；面积 40000px² = 1m²
        assert!((cal.length_m(200.0) - 1.0).abs() < 1e-9);
        assert!((cal.point_distance_m((0.0, 0.0), (200.0, 0.0)) - 1.0).abs() < 1e-9);
        assert!((cal.area_m2(40_000.0) - 1.0).abs() < 1e-9);
        // 已知像素距离版结果一致
        assert_eq!(calibrate_from_pixel_distance(720.0, 3.6), Some(cal));
        // 手动量测：200×200px 方框周长 4m、面积 1m²（点序反转面积不变）
        let square = [(0.0, 0.0), (200.0, 0.0), (200.0, 200.0), (0.0, 200.0)];
        assert!((manual_measure_length_m(&cal, &square, true) - 4.0).abs() < 1e-9);
        assert!((manual_measure_length_m(&cal, &square, false) - 3.0).abs() < 1e-9);
        assert!((manual_measure_area_m2(&cal, &square) - 1.0).abs() < 1e-9);
        let mut reversed = square;
        reversed.reverse();
        assert!((manual_measure_area_m2(&cal, &reversed) - 1.0).abs() < 1e-9);
        assert_eq!(manual_measure_length_m(&cal, &[(0.0, 0.0)], false), 0.0);
        assert_eq!(manual_measure_area_m2(&cal, &square[..2]), 0.0);
        // 无效输入返回 None，不猜比例
        assert!(calibrate_two_point((1.0, 1.0), (1.0, 1.0), 3.6).is_none());
        assert!(calibrate_two_point((0.0, 0.0), (100.0, 0.0), 0.0).is_none());
        assert!(calibrate_two_point((0.0, 0.0), (100.0, 0.0), -1.0).is_none());
        assert!(calibrate_two_point((f64::NAN, 0.0), (100.0, 0.0), 1.0).is_none());
        assert!(calibrate_from_pixel_distance(0.0, 1.0).is_none());
        assert!(calibrate_from_pixel_distance(100.0, f64::INFINITY).is_none());
    }

    #[test]
    fn pdf_vector_with_image_underlay_imports_vector() {
        // 矢量 + 栅格底图：导入矢量，图片计数并在 note 提示忽略
        let content = "q 612 0 0 792 0 0 cm /Im1 Do Q 1 0 0 RG 0.5 w 72 72 144 72 re S\n";
        let path = write_temp_pdf("gcsp_pdf_underlay_test.pdf", &build_pdf(&[(content, true)]));
        let doc = load_cad_file(&path).expect("load pdf with underlay");
        let _ = std::fs::remove_file(&path);
        assert_eq!(doc.primitives.len(), 1);
        assert_eq!(doc.diagnostics.unsupported_count, 1);
        assert!(doc.underlay.is_none(), "1x1 1bit 小图不作底图");
        assert!(doc.note.contains("图片"), "{}", doc.note);
    }

    #[test]
    fn pdf_rotate_90_swaps_rect_width_height() {
        // 矩形 144×72pt（宽>高）；/Rotate 90 后显示宽高互换（72×144pt）
        let content = "1 0 0 RG 0.5 w 72 72 144 72 re S\n";
        let path = write_temp_pdf(
            "gcsp_pdf_rotate90_test.pdf",
            &build_pdf_ex(&[(content, false, "/Rotate 90")], ""),
        );
        let doc = load_cad_file(&path).expect("load rotated pdf");
        let _ = std::fs::remove_file(&path);
        assert!(doc.note.contains("Rotate"), "{}", doc.note);
        assert!(doc.note.contains("旋转已处理"), "{}", doc.note);
        let region = &doc.layers["PDF-红-0.50"].closed_regions[0];
        let (w, h) = (
            region.bounds.2 - region.bounds.0,
            region.bounds.3 - region.bounds.1,
        );
        // 72pt=25.4mm 宽、144pt=50.8mm 高，面积不变
        assert!(
            (w - 25.4).abs() < 1e-9 && (h - 50.8).abs() < 1e-9,
            "{region:?}"
        );
        assert!((region.area_raw - 50.8 * 25.4).abs() < 1e-6, "{region:?}");
        // 位置：u=72..216,v=72..144 -> 显示 x=v=72..144pt=25.4..50.8mm，y=u=25.4..76.2mm
        assert!(
            (region.bounds.0 - 25.4).abs() < 1e-9 && (region.bounds.1 - 25.4).abs() < 1e-9,
            "{region:?}"
        );
    }

    #[test]
    fn pdf_rotate_inherited_and_180() {
        // /Rotate 放 Pages 根节点（继承）+ 180 度：矩形位置翻到对角
        let content = "1 0 0 RG 0.5 w 72 72 144 72 re S\n";
        let path = write_temp_pdf(
            "gcsp_pdf_rotate180_test.pdf",
            &build_pdf_ex(&[(content, false, "")], "/Rotate 180"),
        );
        let doc = load_cad_file(&path).expect("load rotate180 pdf");
        let _ = std::fs::remove_file(&path);
        let region = &doc.layers["PDF-红-0.50"].closed_regions[0];
        // 显示 x = 612-(72..216)=396..540pt=139.7..190.5mm，y=v=72..144pt=25.4..50.8mm
        assert!(
            (region.bounds.0 - 139.7).abs() < 1e-9 && (region.bounds.2 - 190.5).abs() < 1e-9,
            "{region:?}"
        );
        assert!(
            (region.bounds.1 - 25.4).abs() < 1e-9 && (region.bounds.3 - 50.8).abs() < 1e-9,
            "{region:?}"
        );
    }

    #[test]
    fn pdf_cropbox_clips_line_and_polygon() {
        // CropBox [72 72 288 288]（216×216pt）：横线穿框被裁、框外线丢弃、
        // 矩形伸出框外被裁成 72×72pt
        let content = concat!(
            "0 0 0 RG 1 w 0 180 m 612 180 l S\n",
            "0 600 m 612 600 l S\n",
            "1 0 0 RG 0.5 w 216 216 144 144 re S\n",
        );
        let path = write_temp_pdf(
            "gcsp_pdf_cropbox_test.pdf",
            &build_pdf_ex(&[(content, false, "/CropBox [72 72 288 288]")], ""),
        );
        let doc = load_cad_file(&path).expect("load cropbox pdf");
        let _ = std::fs::remove_file(&path);
        assert!(doc.note.contains("CropBox"), "{}", doc.note);
        assert!(doc.note.contains("裁剪已处理"), "{}", doc.note);
        // 只剩裁后横线 + 裁后矩形
        assert_eq!(doc.primitives.len(), 2, "{:?}", doc.primitives);
        let line = doc
            .primitives
            .iter()
            .find_map(|p| match p {
                CadPrimitive::Line { x1, y1, x2, y2, .. } => Some((*x1, *y1, *x2, *y2)),
                _ => None,
            })
            .expect("clipped line");
        // x: 72..288pt 相对框左 0..216pt = 0..76.2mm；y: 框高216-(180-72)=108pt=38.1mm
        assert!(
            line.0.abs() < 1e-9 && (line.2 - 76.2).abs() < 1e-9,
            "{line:?}"
        );
        assert!(
            (line.1 - 38.1).abs() < 1e-9 && (line.3 - 38.1).abs() < 1e-9,
            "{line:?}"
        );
        let region = &doc.layers["PDF-红-0.50"].closed_regions[0];
        assert!((region.area_raw - 25.4 * 25.4).abs() < 1e-6, "{region:?}");
        assert!((region.bounds.2 - 76.2).abs() < 1e-9, "{region:?}");
    }

    #[test]
    fn pdf_text_extraction_operators_and_decoding() {
        // 几何线 + Tj/TJ/'/" 四种文字操作 + UTF-16BE 十六进制串(2Φ25) + Latin1
        let content = concat!(
            "0 0 0 RG 1 w 72 72 m 216 72 l S\n",
            "BT /F1 12 Tf 72 720 Td (KL1\\(2\\) 300x600) Tj ET\n",
            "BT /F1 12 Tf 72 690 Td [(G4) -300 (12)] TJ ET\n",
            "BT /F1 12 Tf 14 TL 72 660 Td (N2) ' ET\n",
            "BT /F1 12 Tf 14 TL 72 630 Td 1 2 (4C25) \" ET\n",
            "BT /F1 12 Tf 72 600 Td <FEFF003203A600320035> Tj ET\n",
            "BT /F1 12 Tf 72 570 Td (caf\\351) Tj ET\n",
        );
        let path = write_temp_pdf("gcsp_pdf_text_test.pdf", &build_pdf(&[(content, false)]));
        let doc = load_cad_file(&path).expect("load pdf with text");
        let _ = std::fs::remove_file(&path);
        let texts: Vec<&str> = doc.text_items.iter().map(|t| t.text.as_str()).collect();
        assert_eq!(
            texts,
            ["KL1(2) 300x600", "G4 12", "N2", "4C25", "2Φ25", "café"],
            "{texts:?}"
        );
        assert!(doc.text_items.iter().all(|t| t.layer == "PDF文字"));
        // 首条位置：72,720pt -> x=25.4mm，y=(792-720)pt=25.4mm
        assert!(
            (doc.text_items[0].x - 25.4).abs() < 1e-9,
            "{:?}",
            doc.text_items[0]
        );
        assert!(
            (doc.text_items[0].y - 25.4).abs() < 1e-9,
            "{:?}",
            doc.text_items[0]
        );
        assert!(doc.layers.contains_key("PDF文字"));
        assert_eq!(doc.layers["PDF文字"].text_count, 6);
        assert!(doc.note.contains("提取文字 6 条"), "{}", doc.note);
        // 提取文字可喂平法解析（KL1 构件、4C25、2Φ25 至少 3 条）
        let anns = crate::parse_rebar_annotations(&doc.text_items);
        assert!(anns.len() >= 3, "{anns:?}");
    }

    #[test]
    fn pdf_string_decode_variants() {
        assert_eq!(decode_pdf_string(b"KL1"), "KL1");
        // UTF-16BE 无 BOM（零字节分布判定）
        assert_eq!(
            decode_pdf_string(&[0, b'2', 0x03, 0xA6, 0, b'2', 0, b'5']),
            "2Φ25"
        );
        // UTF-8
        assert_eq!(decode_pdf_string("Φ8@100".as_bytes()), "Φ8@100");
        // Latin1
        assert_eq!(decode_pdf_string(&[b'c', b'a', b'f', 0xE9]), "café");
    }

    /// zlib 存储块（不压缩）封装：测试里造 FlateDecode 流免引 flate 依赖
    fn zlib_stored(data: &[u8]) -> Vec<u8> {
        let mut out = vec![0x78u8, 0x01];
        let chunks: Vec<&[u8]> = if data.is_empty() {
            vec![&[]]
        } else {
            data.chunks(65535).collect()
        };
        for (i, chunk) in chunks.iter().enumerate() {
            out.push(if i + 1 == chunks.len() { 1 } else { 0 });
            let len = chunk.len() as u16;
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&(!len).to_le_bytes());
            out.extend_from_slice(chunk);
        }
        let (mut a, mut b) = (1u32, 0u32);
        for &byte in data {
            a = (a + byte as u32) % 65521;
            b = (b + a) % 65521;
        }
        out.extend_from_slice(&((b << 16) | a).to_be_bytes());
        out
    }

    /// 单页 PDF（612x792pt）+ 一张自定义图片 XObject /Im1
    fn build_pdf_with_image(content: &str, image_dict: &str, stream: &[u8]) -> Vec<u8> {
        let mut objects: BTreeMap<usize, Vec<u8>> = BTreeMap::new();
        objects.insert(1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
        objects.insert(2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec());
        objects.insert(
            3,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
              /Resources << /XObject << /Im1 5 0 R >> >> /Contents 4 0 R >>"
                .to_vec(),
        );
        objects.insert(
            4,
            format!(
                "<< /Length {} >>\nstream\n{}\nendstream",
                content.len(),
                content
            )
            .into_bytes(),
        );
        let mut img = format!(
            "<< /Type /XObject /Subtype /Image {image_dict} /Length {} >>\nstream\n",
            stream.len()
        )
        .into_bytes();
        img.extend_from_slice(stream);
        img.extend_from_slice(b"\nendstream");
        objects.insert(5, img);
        let mut out: Vec<u8> = b"%PDF-1.4\n".to_vec();
        let mut offsets: BTreeMap<usize, usize> = BTreeMap::new();
        for (id, body) in &objects {
            offsets.insert(*id, out.len());
            out.extend_from_slice(format!("{id} 0 obj\n").as_bytes());
            out.extend_from_slice(body);
            out.extend_from_slice(b"\nendobj\n");
        }
        let xref_at = out.len();
        out.extend_from_slice(b"xref\n0 6\n0000000000 65535 f \n");
        for id in 1..6 {
            out.extend_from_slice(format!("{:010} 00000 n \n", offsets[&id]).as_bytes());
        }
        out.extend_from_slice(
            format!("trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{xref_at}\n%%EOF\n").as_bytes(),
        );
        out
    }

    #[test]
    fn pdf_scanned_flate_rgb_predictor_underlay() {
        // 8x4 RGB：上两行红、下两行蓝；Predictor 12（PNG Up 过滤行验证还原）
        let red_row: Vec<u8> = [230u8, 30, 30].repeat(8);
        let blue_row: Vec<u8> = [30u8, 30, 230].repeat(8);
        let mut raw = Vec::new();
        raw.push(0); // filter None
        raw.extend_from_slice(&red_row);
        raw.push(2); // filter Up：与上一行差 0
        raw.extend_from_slice(&[0u8; 24]);
        raw.push(0);
        raw.extend_from_slice(&blue_row);
        raw.push(2);
        raw.extend_from_slice(&[0u8; 24]);
        let pdf = build_pdf_with_image(
            "q 612 0 0 792 0 0 cm /Im1 Do Q\n",
            "/Width 8 /Height 4 /ColorSpace /DeviceRGB /BitsPerComponent 8 \
             /Filter /FlateDecode \
             /DecodeParms << /Predictor 12 /Columns 8 /Colors 3 /BitsPerComponent 8 >>",
            &zlib_stored(&raw),
        );
        let path = write_temp_pdf("gcsp_pdf_scanned_flate_test.pdf", &pdf);
        let doc = load_cad_file(&path).expect("scanned flate pdf as underlay");
        let _ = std::fs::remove_file(&path);
        assert!(doc.primitives.is_empty());
        let underlay = doc.underlay.as_ref().expect("underlay extracted");
        assert_eq!((underlay.width_px, underlay.height_px), (8, 4));
        // bounds 为页面 pt 尺寸
        assert_eq!(underlay.bounds, (0.0, 0.0, 612.0, 792.0));
        assert_eq!(doc.bounds, underlay.bounds);
        assert_eq!(
            (doc.scale, doc.unit_label.as_str(), doc.unit_source),
            (1.0, "未校准", UnitSource::Inferred)
        );
        assert_eq!(
            doc.layers[UNDERLAY_LAYER_NAME].semantic,
            crate::LayerSemantic::NonQuantifiable
        );
        assert!(
            doc.note.contains("扫描") && doc.note.contains("两点校准"),
            "{}",
            doc.note
        );
        // 渲染方向：上红下蓝（图片顶行对应 bounds.3）
        let out = std::env::temp_dir().join("gcsp_pdf_scanned_render_test.png");
        crate::render_cad_preview_png_ex(
            &doc,
            &out,
            306,
            396,
            &crate::CadRenderOptions {
                zoom: 1.0,
                manual_points: vec![(100.0, 100.0), (500.0, 100.0), (500.0, 700.0)],
                manual_closed: true,
                ..Default::default()
            },
        )
        .unwrap();
        let pm = tiny_skia::Pixmap::decode_png(&std::fs::read(&out).unwrap()).unwrap();
        let _ = std::fs::remove_file(&out);
        // beta.23 边距等比后描量多边形覆盖中心，取多边形外底图区采样
        let top = pm.pixel(30, 60).unwrap();
        let bottom = pm.pixel(30, 336).unwrap();
        assert!(top.red() > 150 && top.blue() < 110, "top red: {top:?}");
        assert!(
            bottom.blue() > 150 && bottom.red() < 110,
            "bottom blue: {bottom:?}"
        );
    }

    #[test]
    fn pdf_scanned_dct_jpeg_and_gray_flate_underlay() {
        // DCTDecode：JPEG 直通解码转 PNG 底图
        let mut img = image::RgbImage::new(64, 48);
        for (_x, y, px) in img.enumerate_pixels_mut() {
            *px = if y < 24 {
                image::Rgb([230, 30, 30])
            } else {
                image::Rgb([30, 30, 230])
            };
        }
        let mut jpeg: Vec<u8> = Vec::new();
        image::DynamicImage::ImageRgb8(img)
            .write_to(
                &mut std::io::Cursor::new(&mut jpeg),
                image::ImageFormat::Jpeg,
            )
            .unwrap();
        let pdf = build_pdf_with_image(
            "q 612 0 0 792 0 0 cm /Im1 Do Q\n",
            "/Width 64 /Height 48 /ColorSpace /DeviceRGB /BitsPerComponent 8 \
             /Filter /DCTDecode",
            &jpeg,
        );
        let path = write_temp_pdf("gcsp_pdf_scanned_dct_test.pdf", &pdf);
        let doc = crate::load_cad_file_typed(&path).expect("scanned dct pdf as underlay");
        let _ = std::fs::remove_file(&path);
        let underlay = doc.underlay.as_ref().expect("underlay extracted");
        assert_eq!((underlay.width_px, underlay.height_px), (64, 48));
        assert_eq!(underlay.bounds, (0.0, 0.0, 612.0, 792.0));
        assert_eq!(&underlay.png_bytes().unwrap()[..4], b"\x89PNG");

        // DeviceGray Flate 原始像素（无 Predictor）
        let gray: Vec<u8> = vec![255, 255, 255, 255, 0, 0, 0, 0];
        let pdf = build_pdf_with_image(
            "q 612 0 0 792 0 0 cm /Im1 Do Q\n",
            "/Width 4 /Height 2 /ColorSpace /DeviceGray /BitsPerComponent 8 \
             /Filter /FlateDecode",
            &zlib_stored(&gray),
        );
        let path = write_temp_pdf("gcsp_pdf_scanned_gray_test.pdf", &pdf);
        let doc = load_cad_file(&path).expect("scanned gray pdf as underlay");
        let _ = std::fs::remove_file(&path);
        let underlay = doc.underlay.as_ref().expect("underlay extracted");
        assert_eq!((underlay.width_px, underlay.height_px), (4, 2));
    }

    #[test]
    fn pdf_vector_large_image_becomes_underlay() {
        // 矢量矩形 + 600x400 灰度大图（24 万像素）：底图衬于矢量之下
        let gray = vec![200u8; 600 * 400];
        let pdf = build_pdf_with_image(
            "q 612 0 0 792 0 0 cm /Im1 Do Q 1 0 0 RG 0.5 w 72 72 144 72 re S\n",
            "/Width 600 /Height 400 /ColorSpace /DeviceGray /BitsPerComponent 8 \
             /Filter /FlateDecode",
            &zlib_stored(&gray),
        );
        let path = write_temp_pdf("gcsp_pdf_vector_underlay_test.pdf", &pdf);
        let doc = load_cad_file(&path).expect("vector pdf with underlay");
        let _ = std::fs::remove_file(&path);
        assert_eq!(doc.primitives.len(), 1);
        let underlay = doc.underlay.as_ref().expect("underlay extracted");
        assert_eq!((underlay.width_px, underlay.height_px), (600, 400));
        // bounds 为该页 mm 矩形（612pt=215.9mm、792pt=279.4mm）
        assert!(
            (underlay.bounds.2 - 215.9).abs() < 1e-9
                && (underlay.bounds.3 - 279.4).abs() < 1e-9
                && underlay.bounds.0 == 0.0
                && underlay.bounds.1 == 0.0,
            "{:?}",
            underlay.bounds
        );
        assert_eq!(doc.diagnostics.unsupported_count, 0);
        assert!(doc.layers.contains_key(UNDERLAY_LAYER_NAME));
        assert!(doc.note.contains("栅格底图已提取"), "{}", doc.note);
        // 含底图渲染不崩
        let out = std::env::temp_dir().join("gcsp_pdf_vector_underlay_render.png");
        crate::render_cad_preview_png_ex(
            &doc,
            &out,
            480,
            600,
            &crate::CadRenderOptions {
                zoom: 1.0,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(std::fs::metadata(&out).unwrap().len() > 1000);
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn clip_helpers_unit() {
        let rect = (0.0, 0.0, 100.0, 100.0);
        // 线段穿框
        let (a, b) = clip_segment((-50.0, 50.0), (150.0, 50.0), rect).unwrap();
        assert_eq!((a, b), ((0.0, 50.0), (100.0, 50.0)));
        // 完全在外
        assert!(clip_segment((-50.0, 150.0), (150.0, 150.0), rect).is_none());
        // 折线进出框断成两段
        let runs = clip_open_polyline(
            &[
                (-10.0, 50.0),
                (50.0, 50.0),
                (50.0, 150.0),
                (80.0, 150.0),
                (80.0, 50.0),
            ],
            rect,
        );
        assert_eq!(runs.len(), 2, "{runs:?}");
        // 多边形半出框裁成半个
        let poly = clip_polygon(
            &[(50.0, 0.0), (150.0, 0.0), (150.0, 100.0), (50.0, 100.0)],
            rect,
        );
        assert_eq!(poly.len(), 4, "{poly:?}");
        assert!(poly.iter().all(|p| p.0 <= 100.0 && p.0 >= 50.0));
    }
}

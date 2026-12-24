//! 矢量 PDF 导入（beta.6）：用 lopdf（纯 Rust）解析每页内容流的路径绘制操作，
//! 把直线/矩形/贝塞尔曲线（折线近似）转成与 DXF/DWG 相同的 CadPrimitive。
//!
//! 约定与限制：
//! - 坐标：PDF pt 转 mm（×25.4/72），y 按页高翻转（页顶为 y=0 向下为正，
//!   与纸面阅读方向一致）；多页纵向拼接合并（页间留 10mm 间隔）。
//! - PDF 没有真实图纸比例：scale 暂记 0.001（mm），unit_source=Inferred，
//!   note 明确提示须两点校准/手动比例后才能算量。
//! - 图层按「颜色+线宽」分组命名，如 PDF-红-0.50（线宽单位 pt，含 CTM 缩放）。
//! - 只解析路径/颜色/线宽/变换与图片 XObject 检测；文字不转几何（仅计数），
//!   裁剪路径（W/W*）、虚线、透明度、页面 /Rotate、填充图案不处理。
//! - 无矢量路径但有图片（扫描件）直接报错，提示转 DXF，不做 OCR/矢量化。

use crate::{
    calc_poly_metrics, classify_layer_semantic, points_bounds, polygon_centroid,
    robust_view_bounds, CadDocument, CadPrimitive, ClosedRegionItem, ImportDiagnostics,
    LayerStat, UnitSource,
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

/// PDF 变换矩阵 [a b c d e f]：x' = a·x + c·y + e，y' = b·x + d·y + f
#[derive(Debug, Clone, Copy)]
struct Matrix {
    a: f64, b: f64, c: f64, d: f64, e: f64, f: f64,
}

impl Matrix {
    const IDENTITY: Self = Self { a: 1.0, b: 0.0, c: 0.0, d: 1.0, e: 0.0, f: 0.0 };

    fn apply(&self, x: f64, y: f64) -> Pt {
        (self.a * x + self.c * y + self.e, self.b * x + self.d * y + self.f)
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
        Self { ctm: Matrix::IDENTITY, stroke: (0.0, 0.0, 0.0), fill: (0.0, 0.0, 0.0), width: 1.0 }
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
            unsupported_count: 0,
            form_stack: Vec::new(),
            form_depth: 0,
        }
    }

    fn xform(&self, x: f64, y: f64) -> Pt {
        self.state.ctm.apply(x, y)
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
            let Some(cur) = self.current else { return false };
            self.path.push(Subpath { pts: vec![cur], closed: false });
            self.subpath_start = Some(cur);
        }
        true
    }

    fn move_to(&mut self, x: f64, y: f64) {
        let p = self.xform(x, y);
        self.path.push(Subpath { pts: vec![p], closed: false });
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
        let color = if stroke { self.state.stroke } else { self.state.fill };
        let scale = self.state.ctm.det().abs().sqrt();
        let width_pt = if scale.is_finite() && scale > 0.0 {
            self.state.width * scale
        } else {
            self.state.width
        };
        self.painted.push(PaintedPath { subpaths, stroke, fill, color, width_pt });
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
                    || ref_id.map(|id| self.form_stack.contains(&id)).unwrap_or(false)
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
                            Some(Matrix { a: v[0], b: v[1], c: v[2], d: v[3], e: v[4], f: v[5] })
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
                        let m = Matrix { a: v[0], b: v[1], c: v[2], d: v[3], e: v[4], f: v[5] };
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
                        self.path.push(Subpath { pts: corners.to_vec(), closed: true });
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
                "Tj" | "TJ" | "'" | "\"" => {
                    self.text_count += 1;
                }
                "sh" => {
                    self.unsupported_count += 1;
                }
                // W/W* 裁剪、d 虚线、J/j/M/i/ri、CS/cs 色彩空间、BT/ET/Tf/Td/Tm
                // 等文字与状态操作：不产生几何，忽略（文字仅计数，见上）
                _ => {}
            }
        }
    }
}

/// 三次贝塞尔自适应细分折线近似：控制点到弦的距离 < 0.2pt 或深度到顶时取终点。
fn flatten_cubic(p0: Pt, p1: Pt, p2: Pt, p3: Pt, depth: usize, budget: &mut usize, out: &mut Vec<Pt>) {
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
    let w = if width_pt.is_finite() && width_pt > 0.0 { width_pt } else { 0.0 };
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
            d(a.1).partial_cmp(&d(b.1)).unwrap_or(std::cmp::Ordering::Equal)
        })
        .map(|(idx, _)| *idx)
        .unwrap_or(7)
}

/// 页面盒（CropBox 优先，其次 MediaBox；均可从 Pages 祖先继承）：(x0, y0, x1, y1) pt
fn inherited_page_box(doc: &Document, page_id: ObjectId) -> Option<(f64, f64, f64, f64)> {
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
    let (mut crop, mut media) = (None, None);
    let mut cur_id = Some(page_id);
    for _ in 0..16 {
        let Some(id) = cur_id else { break };
        let Ok(dict) = doc.get_dictionary(id) else { break };
        if crop.is_none() {
            crop = dict.get(b"CropBox").ok().and_then(|o| parse_box(o));
        }
        if media.is_none() {
            media = dict.get(b"MediaBox").ok().and_then(|o| parse_box(o));
        }
        cur_id = dict
            .get(b"Parent")
            .ok()
            .and_then(|o| o.as_reference().ok());
    }
    crop.or(media)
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

/// 矢量 PDF 导入入口（load_cad_file 的 .pdf 分支）。
pub(crate) fn load_pdf_document(
    path: &Path,
    display_name: &str,
    sha: &str,
) -> Result<CadDocument, String> {
    let doc = Document::load(path).map_err(|e| {
        format!("PDF 解析失败：{e}（文件可能损坏或有打开密码；加密 PDF 请先解除密码，或转 DXF 后导入）")
    })?;
    let pages = doc.get_pages();
    if pages.is_empty() {
        return Err("PDF 解析失败：未找到任何页面，请确认文件完整，或转 DXF 后导入".into());
    }
    let page_count = pages.len();

    let mut primitives: Vec<CadPrimitive> = Vec::new();
    let mut layers: BTreeMap<String, LayerStat> = BTreeMap::new();
    let mut diag = ImportDiagnostics::default();
    let (mut min_x, mut min_y, mut max_x, mut max_y) =
        (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    let mut y_offset_mm = 0.0f64;
    let mut image_total = 0usize;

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

        // y 翻转基准：页盒顶边；无页盒时用本页路径的最高点
        let (origin_x_pt, top_pt, page_h_pt) = match inherited_page_box(&doc, *page_id) {
            Some((x0, y0, _x1, y1)) => (x0, y1, y1 - y0),
            None => {
                let (mut lo_x, mut lo_y, mut hi_y) =
                    (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY);
                for p in &interp.painted {
                    for s in &p.subpaths {
                        for &(x, y) in &s.pts {
                            lo_x = lo_x.min(x);
                            lo_y = lo_y.min(y);
                            hi_y = hi_y.max(y);
                        }
                    }
                }
                if lo_x.is_finite() {
                    (lo_x, hi_y, (hi_y - lo_y).max(0.0))
                } else {
                    (0.0, 0.0, 0.0)
                }
            }
        };
        let to_mm = |x_pt: f64, y_pt: f64| -> Pt {
            (
                (x_pt - origin_x_pt) * PT_TO_MM,
                y_offset_mm + (top_pt - y_pt) * PT_TO_MM,
            )
        };

        for painted in &interp.painted {
            let layer = layer_name(painted.color, painted.width_pt);
            let cidx = color_idx(painted.color);
            for sub in &painted.subpaths {
                let mut pts: Vec<Pt> = Vec::with_capacity(sub.pts.len());
                for &(x, y) in &sub.pts {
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
                // 首尾重合视为闭合（CAD 导出的墙线常如此），去掉重复尾点
                let mut closed = sub.closed || painted.fill;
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
                    });
                } else {
                    let (peri, _) = calc_poly_metrics(&pts, false);
                    stat.total_length_raw += peri;
                    primitives.push(CadPrimitive::Polyline {
                        layer: layer.clone(),
                        pts,
                        closed: false,
                        color_idx: cidx,
                    });
                }
            }
        }
        if page_h_pt > 0.0 {
            y_offset_mm += page_h_pt * PT_TO_MM + PAGE_GAP_MM;
        }
    }

    if primitives.is_empty() {
        // 无矢量几何：区分扫描件（有图片）与空文件，都明确报错并指引转 DXF
        if image_total > 0 {
            return Err(
                "扫描PDF不支持：该 PDF 无矢量路径、仅含图片（扫描件/栅格图），无法直接取量。\
                 请转DXF后导入（在 CAD 中描图/矢量化，或让出图方提供 DXF/DWG 原图）。"
                    .into(),
            );
        }
        return Err(
            "该 PDF 未找到矢量路径（空内容或仅文字），无法取量。若为扫描PDF不支持直接导入，\
             请转DXF后导入（或让出图方提供 DXF/DWG 原图）。"
                .into(),
        );
    }

    diag.geometry_count = primitives.len();
    for stat in layers.values_mut() {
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
    if diag.unsupported_count > 0 {
        note.push_str(&format!(
            "另有 {} 个图片/不支持对象已忽略（栅格底图不参与算量）。",
            diag.unsupported_count
        ));
    }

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
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::load_cad_file;

    /// 手写最小 PDF：按页给内容流（可选一张图片 XObject），算好 xref 偏移。
    /// 页盒固定 Letter 612×792pt。
    fn build_pdf(pages: &[(&str, bool)]) -> Vec<u8> {
        // 对象编号：1=Catalog 2=Pages，其后每页 Page/Contents[/Image]
        let mut ids: Vec<(usize, usize, Option<usize>)> = Vec::new();
        let mut next = 3usize;
        for (_, has_image) in pages {
            let page_id = next;
            let content_id = next + 1;
            let image_id = if *has_image { Some(next + 2) } else { None };
            next += if *has_image { 3 } else { 2 };
            ids.push((page_id, content_id, image_id));
        }
        let kids: Vec<String> = ids.iter().map(|(p, _, _)| format!("{p} 0 R")).collect();
        let mut objects: BTreeMap<usize, Vec<u8>> = BTreeMap::new();
        objects.insert(
            1,
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        );
        objects.insert(
            2,
            format!(
                "<< /Type /Pages /Kids [{}] /Count {} >>",
                kids.join(" "),
                pages.len()
            )
            .into_bytes(),
        );
        for (i, (content, _)) in pages.iter().enumerate() {
            let (page_id, content_id, image_id) = ids[i];
            let resources = match image_id {
                Some(img) => format!("<< /XObject << /Im1 {img} 0 R >> >>"),
                None => "<< >>".to_string(),
            };
            objects.insert(
                page_id,
                format!(
                    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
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
        assert!(doc.layers.contains_key("PDF-红-0.50"), "{:?}", doc.layers.keys().collect::<Vec<_>>());
        assert!(doc.layers.contains_key("PDF-蓝-1.00"));
        assert!(doc.layers.contains_key("PDF-黑-0.25"));
        assert!(doc.layers.keys().any(|k| k.starts_with("PDF-灰")), "{:?}", doc.layers.keys().collect::<Vec<_>>());
        assert!(doc.layers.keys().any(|k| k.starts_with("PDF-红")), "CMYK 红应归红色系");

        // 红色矩形：72..216pt × 72..144pt -> x 25.4..76.2mm，
        // y 翻转后 (792-144)*25.4/72=228.6 .. (792-72)*25.4/72=254.0mm，面积 50.8*25.4
        let rect_layer = &doc.layers["PDF-红-0.50"];
        assert_eq!(rect_layer.closed_regions.len(), 1);
        let region = &rect_layer.closed_regions[0];
        assert!((region.area_raw - 50.8 * 25.4).abs() < 1e-6, "{region:?}");
        assert!((region.bounds.0 - 25.4).abs() < 1e-9 && (region.bounds.2 - 76.2).abs() < 1e-9, "{region:?}");
        assert!((region.bounds.1 - 228.6).abs() < 1e-9 && (region.bounds.3 - 254.0).abs() < 1e-9, "{region:?}");

        // 贝塞尔填充曲线：折线近似点数 > 4 且闭合
        let curve = doc
            .primitives
            .iter()
            .find_map(|p| match p {
                CadPrimitive::Polyline { layer, pts, closed: true, .. }
                    if layer.starts_with("PDF-绿") =>
                {
                    Some(pts)
                }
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
        assert!((black.0 - 25.4).abs() < 1e-9 && (black.1 - 50.8).abs() < 1e-9, "{black:?}");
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
        assert!((ys[1] - ys[0] - (279.4 + PAGE_GAP_MM)).abs() < 1e-9, "{ys:?}");
    }

    #[test]
    fn pdf_scanned_image_only_and_empty_error() {
        // 扫描件：只有图片 XObject，无矢量路径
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
    fn pdf_vector_with_image_underlay_imports_vector() {
        // 矢量 + 栅格底图：导入矢量，图片计数并在 note 提示忽略
        let content = "q 612 0 0 792 0 0 cm /Im1 Do Q 1 0 0 RG 0.5 w 72 72 144 72 re S\n";
        let path = write_temp_pdf("gcsp_pdf_underlay_test.pdf", &build_pdf(&[(content, true)]));
        let doc = load_cad_file(&path).expect("load pdf with underlay");
        let _ = std::fs::remove_file(&path);
        assert_eq!(doc.primitives.len(), 1);
        assert_eq!(doc.diagnostics.unsupported_count, 1);
        assert!(doc.note.contains("图片"), "{}", doc.note);
    }
}

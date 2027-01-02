//! DXF 实体导入与图块（INSERT）递归展开（beta.15 步骤2）。
//!
//! 旧版导入只记录 INSERT 的块名/插入点计数，块内线/弧/文字全部丢失，
//! 门窗柱图块识别不到。本模块把顶层实体与块内实体走同一条发射路径：
//! INSERT 按 `p' = 插入点 + 旋转 × 缩放 × (p - 块基点)` 仿射变换递归
//! 展开（含负缩放镜像、阵列插入、嵌套，深度上限
//! `MAX_BLOCK_EXPAND_DEPTH` 防循环），展开图元/闭合环/文字带来源实例
//! 索引 `block_instance`，与 `block_counts` 实例计数防重复计量。
//!
//! 过滤：图纸空间实体（组码 67）、冻结图层（LAYER flags bit1）、关闭
//! 图层（颜色组码 62 为负）、不可见实体（组码 60=1）跳过并诊断计数。
//! dxf crate 不暴露图层 flags（70 组码被丢弃），冻结状态由文本扫描
//! TABLES/LAYER 记录取得（`scan_dxf_layer_flags`，与 $INSUNITS 文本
//! 扫描同一思路）；关闭状态取 `drawing.layers()` 的 `is_layer_on`。
//!
//! 继承规则（AutoCAD 语义）：块内 0 层实体继承插入实例的图层；
//! ByBlock 颜色（62=0）继承插入实例颜色；ByLayer（62=256）取所在
//! （解析后）图层的颜色。
//!
//! 圆/弧在非均匀缩放下变椭圆：相似变换（均匀缩放，含镜像）仍输出
//! Circle/Arc（镜像时弧起止角交换、方向反转）；否则采样为折线
//! Polyline（闭合椭圆面积用 π|U×V| 精确值）。多段线 bulge 弧段采样
//! 为折线点，闭合面积用圆弧段修正 `½r²(θ−sinθ)`（经仿射行列式
//! 缩放）精确计算，周长在相似变换下用弧长精确值。
//!
//! DWG 路径：acadrust 转出的 DXF 是标准 BLOCKS 定义 + ENTITIES 中
//! INSERT（不炸开），走同一展开，不会双重展开；代理图形注入保持源
//! 实体 owner（块内代理回到块定义），且有旁路统计时不再解码代理
//! 实体，避免注入图形与展开解码双份。

use crate::proxy;
use crate::{
    BlockInstance, CadPrimitive, CadTextItem, ClosedRegionItem, ImportDiagnostics, LayerStat,
    MAX_BLOCK_EXPAND_DEPTH, MAX_CAD_TEXT_ITEMS, calc_poly_metrics, clean_cad_text, points_bounds,
    polygon_centroid,
};
use dxf::Drawing;
use dxf::entities::{Entity, EntityType};
use std::collections::{BTreeMap, HashMap, HashSet};

/// 展开图元总量预算：防阵列×嵌套爆炸（如 MINSERT 32767×32767）。
/// 超出后 INSERT 只计数不展开，诊断 `skipped_block_expansion_limit_count`。
pub(crate) const MAX_EXPANDED_PRIMITIVES: usize = 2_000_000;
/// 图块实例总量预算（阵列元素 + 嵌套实例）。
pub(crate) const MAX_BLOCK_INSTANCES: usize = 200_000;

/// 二维仿射变换：x' = a·x + b·y + e，y' = c·x + d·y + f。
#[derive(Debug, Clone, Copy)]
pub(crate) struct Affine {
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    e: f64,
    f: f64,
}

impl Affine {
    pub(crate) fn identity() -> Self {
        Self {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            e: 0.0,
            f: 0.0,
        }
    }
    fn translation(x: f64, y: f64) -> Self {
        Self {
            e: x,
            f: y,
            ..Self::identity()
        }
    }
    /// self ∘ other（先 other 后 self）
    fn compose(self, other: Self) -> Self {
        Self {
            a: self.a * other.a + self.b * other.c,
            b: self.a * other.b + self.b * other.d,
            c: self.c * other.a + self.d * other.c,
            d: self.c * other.b + self.d * other.d,
            e: self.a * other.e + self.b * other.f + self.e,
            f: self.c * other.e + self.d * other.f + self.f,
        }
    }
    fn apply(self, x: f64, y: f64) -> (f64, f64) {
        (
            self.a * x + self.b * y + self.e,
            self.c * x + self.d * y + self.f,
        )
    }
    fn apply_vec(self, x: f64, y: f64) -> (f64, f64) {
        (self.a * x + self.b * y, self.c * x + self.d * y)
    }
    fn det(self) -> f64 {
        self.a * self.d - self.b * self.c
    }
    /// 相似变换（旋转/镜像 + 均匀缩放）时返回缩放系数 |s|。
    fn similarity_scale(self) -> Option<f64> {
        let u = (self.a, self.c); // 基向量 (1,0) 的像
        let v = (self.b, self.d); // 基向量 (0,1) 的像
        let lu = (u.0 * u.0 + u.1 * u.1).sqrt();
        let lv = (v.0 * v.0 + v.1 * v.1).sqrt();
        if lu <= 1e-12 || lv <= 1e-12 {
            return None;
        }
        let dot = u.0 * v.0 + u.1 * v.1;
        if (lu - lv).abs() <= 1e-7 * lu.max(lv) && dot.abs() <= 1e-7 * lu * lv {
            Some(lu)
        } else {
            None
        }
    }
}

/// INSERT 的局部变换（不含外层 ctx 与阵列偏移）：
/// T(插入点) ∘ OCS基 ∘ R(旋转) ∘ S(sx, sy) ∘ T(−块基点)。
/// OCS 基仅处理 extrusion=(0,0,±1)：−1 时 x 轴翻转（镜像插入的
/// 另一种写法）；倾斜 extrusion 投影忽略。z 缩放不影响二维几何。
fn insert_affine(
    ins: &dxf::entities::Insert,
    base: (f64, f64),
    array_offset: (f64, f64),
) -> Affine {
    let rot = ins.rotation.to_radians();
    let (sin, cos) = rot.sin_cos();
    let flip_x = if ins.extrusion_direction.z < 0.0 {
        -1.0
    } else {
        1.0
    };
    // R ∘ S
    let rs = Affine {
        a: cos * ins.x_scale_factor,
        b: -sin * ins.y_scale_factor,
        c: sin * ins.x_scale_factor,
        d: cos * ins.y_scale_factor,
        e: 0.0,
        f: 0.0,
    };
    // OCS 基 diag(flip_x, 1)
    let basis = Affine {
        a: flip_x,
        ..Affine::identity()
    };
    Affine::translation(
        ins.location.x + array_offset.0,
        ins.location.y + array_offset.1,
    )
    .compose(basis)
    .compose(rs)
    .compose(Affine::translation(-base.0, -base.1))
}

/// 阵列偏移（列/行间距沿插入旋转后的轴向，不乘缩放系数）：
/// offset = OCS基 ∘ R(θ) · (列×列距, 行×行距)。
fn array_offset(ins: &dxf::entities::Insert, col: i64, row: i64) -> (f64, f64) {
    let rot = ins.rotation.to_radians();
    let (sin, cos) = rot.sin_cos();
    let dx = col as f64 * ins.column_spacing;
    let dy = row as f64 * ins.row_spacing;
    let flip_x = if ins.extrusion_direction.z < 0.0 {
        -1.0
    } else {
        1.0
    };
    (flip_x * (cos * dx - sin * dy), sin * dx + cos * dy)
}

/// 文本扫描 DXF TABLES 段 LAYER 记录的 flags（组码 70）：
/// dxf crate 丢弃该组码，冻结状态（bit1）只能这样取得。
/// 按组码对（两行一组）解析，只认 TABLES→LAYER 表内的 LAYER 记录，
/// 避免误读实体/块里的同名组码。二进制 DXF（含 NUL）返回空。
pub(crate) fn scan_dxf_layer_flags(text: &str) -> HashMap<String, i32> {
    let mut out = HashMap::new();
    if text.contains('\0') {
        return out;
    }
    let lines: Vec<&str> = text.lines().collect();
    let mut i = 0usize;
    let mut in_tables = false;
    let mut in_layer_table = false;
    let mut cur_name: Option<String> = None;
    let mut cur_flags: i32 = 0;
    let flush = |name: &mut Option<String>, flags: &mut i32, out: &mut HashMap<String, i32>| {
        if let Some(n) = name.take() {
            out.insert(n, *flags);
        }
        *flags = 0;
    };
    while i + 1 < lines.len() {
        let code: i32 = match lines[i].trim().parse() {
            Ok(c) => c,
            Err(_) => {
                i += 1;
                continue;
            }
        };
        let value = lines[i + 1].trim();
        i += 2;
        match (code, value) {
            (0, "SECTION") => {}
            (2, "TABLES") if !in_tables => in_tables = true,
            (0, "ENDSEC") => {
                flush(&mut cur_name, &mut cur_flags, &mut out);
                in_tables = false;
                in_layer_table = false;
            }
            (0, "TABLE") if in_tables => in_layer_table = false,
            (2, "LAYER") if in_tables && cur_name.is_none() => in_layer_table = true,
            (0, "LAYER") if in_layer_table => {
                flush(&mut cur_name, &mut cur_flags, &mut out);
                cur_name = Some(String::new());
            }
            (0, "ENDTAB") if in_layer_table => {
                flush(&mut cur_name, &mut cur_flags, &mut out);
                in_layer_table = false;
            }
            (2, name) if in_layer_table && cur_name.as_deref() == Some("") => {
                cur_name = Some(name.to_string());
            }
            (70, flags) if in_layer_table && cur_name.is_some() => {
                cur_flags = flags.parse().unwrap_or(0);
            }
            _ => {}
        }
    }
    flush(&mut cur_name, &mut cur_flags, &mut out);
    out
}

/// 发射上下文：当前坐标系到模型空间的变换 + 继承图层/颜色 + 来源实例。
#[derive(Debug, Clone)]
struct EmitCtx {
    affine: Affine,
    /// 块内 0 层实体继承的图层（顶层为 None，0 层即 "0"）
    inherited_layer: Option<String>,
    /// ByBlock 颜色继承的插入实例颜色（顶层为 None → 7）
    inherited_color: Option<i16>,
    /// 来源图块实例索引（展开图元标记用）
    block_instance: Option<usize>,
    /// 包含层深度：顶层 0，顶层 INSERT 的实例为 1
    depth: usize,
}

impl EmitCtx {
    fn top() -> Self {
        Self {
            affine: Affine::identity(),
            inherited_layer: None,
            inherited_color: None,
            block_instance: None,
            depth: 0,
        }
    }
}

/// DXF 导入构建器：顶层实体与块内实体统一经 `emit_entity` 发射。
pub(crate) struct DxfImportBuilder<'a> {
    blocks: HashMap<String, &'a dxf::Block>,
    layer_colors: HashMap<String, i16>,
    frozen_layers: HashSet<String>,
    off_layers: HashSet<String>,
    /// DWG 内置转换已注入代理图形（旁路统计存在）时不再解码代理实体
    proxy_already_extracted: bool,

    pub primitives: Vec<CadPrimitive>,
    pub block_instances: Vec<BlockInstance>,
    pub text_items: Vec<CadTextItem>,
    pub layers: BTreeMap<String, LayerStat>,
    pub diag: ImportDiagnostics,
    pub bounds: (f64, f64, f64, f64),
    pub proxy_extracted_entities: usize,
    pub proxy_lost_entities: usize,
    /// DXF 310 解码提取出的图形条数（多段线+文字）
    pub proxy_extracted_item_count: usize,
}

impl<'a> DxfImportBuilder<'a> {
    pub(crate) fn new(
        drawing: &'a Drawing,
        dxf_text: Option<&str>,
        proxy_already_extracted: bool,
    ) -> Self {
        // 块定义按大写名索引（AutoCAD 块名大小写不敏感）；同名取首个。
        // *Model_Space/*Paper_Space 等系统块不参与展开（其内容即
        // ENTITIES/图纸空间，展开会双重计数）。
        let mut blocks: HashMap<String, &'a dxf::Block> = HashMap::new();
        for block in drawing.blocks() {
            let key = block.name.to_ascii_uppercase();
            if key.starts_with("*MODEL_SPACE") || key.starts_with("*PAPER_SPACE") {
                continue;
            }
            blocks.entry(key).or_insert(block);
        }
        let mut layer_colors = HashMap::new();
        let mut off_layers = HashSet::new();
        for layer in drawing.layers() {
            layer_colors.insert(
                layer.name.clone(),
                layer.color.index().map(|i| i as i16).unwrap_or(7),
            );
            if !layer.is_layer_on {
                off_layers.insert(layer.name.clone());
            }
        }
        let frozen_layers: HashSet<String> = dxf_text
            .map(scan_dxf_layer_flags)
            .unwrap_or_default()
            .into_iter()
            .filter(|(_, flags)| flags & 1 != 0)
            .map(|(name, _)| name)
            .collect();
        Self {
            blocks,
            layer_colors,
            frozen_layers,
            off_layers,
            proxy_already_extracted,
            primitives: Vec::new(),
            block_instances: Vec::new(),
            text_items: Vec::new(),
            layers: BTreeMap::new(),
            diag: ImportDiagnostics::default(),
            bounds: (
                f64::INFINITY,
                f64::INFINITY,
                f64::NEG_INFINITY,
                f64::NEG_INFINITY,
            ),
            proxy_extracted_entities: 0,
            proxy_lost_entities: 0,
            proxy_extracted_item_count: 0,
        }
    }

    fn stat_mut(&mut self, layer: &str) -> &mut LayerStat {
        self.layers
            .entry(layer.to_string())
            .or_insert_with(|| LayerStat {
                layer_name: layer.to_string(),
                visible: true,
                ..Default::default()
            })
    }

    fn expand_pt(&mut self, x: f64, y: f64) {
        if x.is_finite() && y.is_finite() {
            self.bounds.0 = self.bounds.0.min(x);
            self.bounds.1 = self.bounds.1.min(y);
            self.bounds.2 = self.bounds.2.max(x);
            self.bounds.3 = self.bounds.3.max(y);
        }
    }

    /// 解析实体图层：空→"0"；块内 0 层继承插入图层。
    fn resolve_layer(&self, entity: &Entity, ctx: &EmitCtx) -> String {
        let raw = entity.common.layer.trim();
        if raw.is_empty() || raw == "0" {
            if let Some(inherited) = &ctx.inherited_layer {
                return inherited.clone();
            }
            return "0".to_string();
        }
        entity.common.layer.clone()
    }

    /// 解析实体颜色：ByBlock→插入颜色，ByLayer→图层颜色，显式→本身。
    fn resolve_color(&self, entity: &Entity, ctx: &EmitCtx, layer: &str) -> i16 {
        let color = &entity.common.color;
        if color.is_by_block() {
            ctx.inherited_color.unwrap_or(7)
        } else if color.is_by_layer() {
            self.layer_colors.get(layer).copied().unwrap_or(7)
        } else {
            color.index().map(|i| i as i16).unwrap_or(7)
        }
    }

    /// 图层是否被冻结/关闭（按解析后图层判断，返回跳过原因计数槽）。
    fn layer_skip(&self, layer: &str) -> Option<LayerSkip> {
        if self.frozen_layers.contains(layer) {
            Some(LayerSkip::Frozen)
        } else if self.off_layers.contains(layer) {
            Some(LayerSkip::Off)
        } else {
            None
        }
    }

    fn count_layer_skip(&mut self, skip: LayerSkip) {
        match skip {
            LayerSkip::Frozen => self.diag.skipped_frozen_layer_count += 1,
            LayerSkip::Off => self.diag.skipped_off_layer_count += 1,
        }
    }

    /// 加入一条图元并更新图层长度/闭合环/诊断/范围。
    /// `closed` 为 (面积, 周长, 中心, 范围)（图纸原始单位）。
    fn add_primitive(
        &mut self,
        prim: CadPrimitive,
        length_raw: f64,
        closed: Option<(f64, f64, (f64, f64), (f64, f64, f64, f64))>,
        ctx: &EmitCtx,
    ) {
        match &prim {
            CadPrimitive::Line { x1, y1, x2, y2, .. } => {
                self.expand_pt(*x1, *y1);
                self.expand_pt(*x2, *y2);
            }
            CadPrimitive::Polyline { pts, .. } => {
                for &(x, y) in pts {
                    self.expand_pt(x, y);
                }
            }
            CadPrimitive::Circle { cx, cy, r, .. } | CadPrimitive::Arc { cx, cy, r, .. } => {
                self.expand_pt(cx - r, cy - r);
                self.expand_pt(cx + r, cy + r);
            }
        }
        let layer = prim.layer().to_string();
        self.diag.geometry_count += 1;
        if ctx.block_instance.is_some() {
            self.diag.expanded_block_primitive_count += 1;
        }
        if let Some((area, _, _, _)) = &closed {
            if *area > 1e-6 {
                self.diag.closed_count += 1;
            }
        }
        let stat = self.stat_mut(&layer);
        stat.total_length_raw += length_raw;
        if let Some((area, peri, center, bounds)) = closed {
            if area > 1e-6 {
                stat.closed_regions.push(
                    ClosedRegionItem::new(layer, area, peri, center, bounds)
                        .with_block_instance(ctx.block_instance),
                );
            }
        }
        self.primitives.push(prim);
    }

    fn add_text(&mut self, layer: String, raw_text: &str, x: f64, y: f64, ctx: &EmitCtx) {
        self.diag.text_count += 1;
        if ctx.block_instance.is_some() {
            self.diag.expanded_block_text_count += 1;
        }
        self.stat_mut(&layer).text_count += 1;
        let text = clean_cad_text(raw_text);
        if !text.is_empty() && self.text_items.len() < MAX_CAD_TEXT_ITEMS {
            self.text_items.push(CadTextItem {
                layer,
                text,
                x,
                y,
                block_instance: ctx.block_instance,
            });
        }
    }

    /// 发射一个实体（顶层或块内）。过滤顺序：图纸空间 → 不可见 →
    /// 冻结/关闭图层（按解析图层；INSERT 在冻结/关闭层时整块跳过、
    /// 不登记实例，与 AutoCAD 显示/计量语义一致）。
    fn emit_entity(&mut self, entity: &Entity, ctx: &EmitCtx) {
        if entity.common.is_in_paper_space {
            self.diag.skipped_paper_space_count += 1;
            return;
        }
        if !entity.common.is_visible {
            self.diag.skipped_invisible_entity_count += 1;
            return;
        }
        let layer = self.resolve_layer(entity, ctx);
        if let Some(skip) = self.layer_skip(&layer) {
            self.count_layer_skip(skip);
            return;
        }
        let color_idx = self.resolve_color(entity, ctx, &layer);

        match &entity.specific {
            EntityType::Insert(ins) => {
                self.emit_insert(ins, layer, color_idx, ctx);
            }
            EntityType::AttributeDefinition(attdef) => {
                // 非恒定 ATTDEF 只是模板，实例值由 INSERT 的 ATTRIB 给出，
                // 展开时不发射（防与属性文字双份）；恒定属性直接显示。
                if attdef.is_constant() && !attdef.is_invisible() {
                    self.stat_mut(&layer).entity_count += 1;
                    let (x, y) = ocs_point(
                        ctx.affine,
                        attdef.location.x,
                        attdef.location.y,
                        attdef.normal.z,
                    );
                    self.add_text(layer, &attdef.value, x, y, ctx);
                }
            }
            EntityType::Attribute(attr) => {
                if !attr.is_invisible() {
                    self.stat_mut(&layer).entity_count += 1;
                    let (x, y) =
                        ocs_point(ctx.affine, attr.location.x, attr.location.y, attr.normal.z);
                    self.add_text(layer, &attr.value, x, y, ctx);
                }
            }
            _ => {
                self.stat_mut(&layer).entity_count += 1;
                self.emit_geometry(entity, layer, color_idx, ctx);
            }
        }
    }

    fn emit_geometry(&mut self, entity: &Entity, layer: String, color_idx: i16, ctx: &EmitCtx) {
        match &entity.specific {
            EntityType::Line(line) => {
                let (x1, y1) = ctx.affine.apply(line.p1.x, line.p1.y);
                let (x2, y2) = ctx.affine.apply(line.p2.x, line.p2.y);
                let len = ((x2 - x1).powi(2) + (y2 - y1).powi(2)).sqrt();
                self.add_primitive(
                    CadPrimitive::Line {
                        layer,
                        x1,
                        y1,
                        x2,
                        y2,
                        color_idx,
                        block_instance: ctx.block_instance,
                    },
                    len,
                    None,
                    ctx,
                );
            }
            EntityType::LwPolyline(poly) => {
                // LWPOLYLINE 顶点为 OCS 坐标：extrusion −z 时 x 翻转
                let local = if poly.extrusion_direction.z < 0.0 {
                    ctx.affine.compose(Affine {
                        a: -1.0,
                        ..Affine::identity()
                    })
                } else {
                    ctx.affine
                };
                let vertices: Vec<(f64, f64, f64)> =
                    poly.vertices.iter().map(|v| (v.x, v.y, v.bulge)).collect();
                self.emit_polyline(&vertices, poly.is_closed(), layer, color_idx, ctx, local);
            }
            EntityType::Polyline(poly) => {
                let vertices: Vec<(f64, f64, f64)> = poly
                    .vertices()
                    .map(|v| (v.location.x, v.location.y, v.bulge))
                    .collect();
                self.emit_polyline(
                    &vertices,
                    poly.is_closed(),
                    layer,
                    color_idx,
                    ctx,
                    ctx.affine,
                );
            }
            EntityType::Circle(c) => {
                let flip = if c.normal.z < 0.0 { -1.0 } else { 1.0 };
                self.emit_conic(
                    (c.center.x, c.center.y),
                    (flip * c.radius, 0.0),
                    (0.0, c.radius),
                    0.0,
                    std::f64::consts::TAU,
                    true,
                    layer,
                    color_idx,
                    ctx,
                );
            }
            EntityType::Arc(a) => {
                let flip = if a.normal.z < 0.0 { -1.0 } else { 1.0 };
                let start = a.start_angle.to_radians();
                let mut sweep = (a.end_angle - a.start_angle).rem_euclid(360.0).to_radians();
                if sweep <= 0.0 {
                    sweep = std::f64::consts::TAU;
                }
                self.emit_conic(
                    (a.center.x, a.center.y),
                    (flip * a.radius, 0.0),
                    (0.0, a.radius),
                    start,
                    start + sweep,
                    false,
                    layer,
                    color_idx,
                    ctx,
                );
            }
            EntityType::Ellipse(e) => {
                // 主轴向量 + 次轴 = 主轴垂线 × ratio；参数角起止（弧度）
                let (mx, my) = (e.major_axis.x, e.major_axis.y);
                let minor = (-my * e.minor_axis_ratio, mx * e.minor_axis_ratio);
                let mut sweep =
                    (e.end_parameter - e.start_parameter).rem_euclid(std::f64::consts::TAU);
                let full = sweep <= 1e-9 || (std::f64::consts::TAU - sweep) <= 1e-9;
                if full {
                    sweep = std::f64::consts::TAU;
                }
                self.emit_conic(
                    (e.center.x, e.center.y),
                    (mx, my),
                    minor,
                    e.start_parameter,
                    e.start_parameter + sweep,
                    full,
                    layer,
                    color_idx,
                    ctx,
                );
            }
            EntityType::Text(t) => {
                let (x, y) = ocs_point(ctx.affine, t.location.x, t.location.y, t.normal.z);
                self.add_text(layer, &t.value, x, y, ctx);
            }
            EntityType::MText(m) => {
                // MTEXT 长文本拆在 extended_text（组码 3）+ text（组码 1）
                let mut raw = m.extended_text.concat();
                raw.push_str(&m.text);
                let (x, y) = ctx.affine.apply(m.insertion_point.x, m.insertion_point.y);
                self.add_text(layer, &raw, x, y, ctx);
            }
            EntityType::Solid(s) => {
                // SOLID 四角顺序为 1,2,4,3（按 1,2,3,4 连会自交成蝴蝶形）
                let corners = [
                    (s.first_corner.x, s.first_corner.y),
                    (s.second_corner.x, s.second_corner.y),
                    (s.fourth_corner.x, s.fourth_corner.y),
                    (s.third_corner.x, s.third_corner.y),
                ];
                self.emit_filled_quad(&corners, layer, color_idx, ctx);
            }
            EntityType::Trace(s) => {
                let corners = [
                    (s.first_corner.x, s.first_corner.y),
                    (s.second_corner.x, s.second_corner.y),
                    (s.fourth_corner.x, s.fourth_corner.y),
                    (s.third_corner.x, s.third_corner.y),
                ];
                self.emit_filled_quad(&corners, layer, color_idx, ctx);
            }
            EntityType::Face3D(s) => {
                let corners = [
                    (s.first_corner.x, s.first_corner.y),
                    (s.second_corner.x, s.second_corner.y),
                    (s.third_corner.x, s.third_corner.y),
                    (s.fourth_corner.x, s.fourth_corner.y),
                ];
                self.emit_filled_quad(&corners, layer, color_idx, ctx);
            }
            EntityType::ProxyEntity(proxy_entity) => {
                self.diag.proxy_entity_count += 1;
                if !self.proxy_already_extracted {
                    // graphics_data_string 为多个 310 分块，拼接后才是完整字节；
                    // 坐标为实体所在空间（块内即块局部），统一经 ctx 变换。
                    let graphics_bytes: Vec<u8> = proxy_entity
                        .graphics_data_string
                        .iter()
                        .flatten()
                        .copied()
                        .collect();
                    let items = if graphics_bytes.is_empty() {
                        Vec::new()
                    } else {
                        proxy::decode_proxy_graphics(&graphics_bytes, &layer)
                    };
                    if items.is_empty() {
                        self.proxy_lost_entities += 1;
                    } else {
                        self.proxy_extracted_entities += 1;
                        for item in items {
                            self.emit_proxy_item(item, ctx);
                        }
                    }
                }
            }
            _ => {
                self.diag.unsupported_count += 1;
            }
        }
    }

    fn emit_proxy_item(&mut self, item: proxy::ExtractedProxyGraphic, ctx: &EmitCtx) {
        self.proxy_extracted_item_count += 1;
        match item {
            proxy::ExtractedProxyGraphic::Polyline { layer, pts, closed } => {
                if pts.len() < 2 {
                    return;
                }
                let pts: Vec<(f64, f64)> =
                    pts.iter().map(|&(x, y)| ctx.affine.apply(x, y)).collect();
                let (peri, area) = calc_poly_metrics(&pts, closed);
                self.stat_mut(&layer).entity_count += 1;
                let closed_info = if closed {
                    Some((area, peri, polygon_centroid(&pts), points_bounds(&pts)))
                } else {
                    None
                };
                self.add_primitive(
                    CadPrimitive::Polyline {
                        layer,
                        pts,
                        closed,
                        color_idx: 7,
                        block_instance: ctx.block_instance,
                    },
                    peri,
                    closed_info,
                    ctx,
                );
            }
            proxy::ExtractedProxyGraphic::Text {
                layer, text, x, y, ..
            } => {
                self.stat_mut(&layer).entity_count += 1;
                let (x, y) = ctx.affine.apply(x, y);
                self.add_text(layer, &text, x, y, ctx);
            }
        }
    }

    fn emit_filled_quad(
        &mut self,
        corners: &[(f64, f64); 4],
        layer: String,
        color_idx: i16,
        ctx: &EmitCtx,
    ) {
        let mut pts: Vec<(f64, f64)> = corners
            .iter()
            .map(|&(x, y)| ctx.affine.apply(x, y))
            .collect();
        // 三角形时第三/四角重合，去重
        pts.dedup_by(|a, b| (a.0 - b.0).abs() < 1e-9 && (a.1 - b.1).abs() < 1e-9);
        if pts.len() > 1 {
            let (fx, fy) = pts[0];
            let (lx, ly) = *pts.last().unwrap();
            if (fx - lx).abs() < 1e-9 && (fy - ly).abs() < 1e-9 {
                pts.pop();
            }
        }
        if pts.len() < 3 {
            self.diag.unsupported_count += 1;
            return;
        }
        let (peri, area) = calc_poly_metrics(&pts, true);
        let closed_info = Some((area, peri, polygon_centroid(&pts), points_bounds(&pts)));
        self.add_primitive(
            CadPrimitive::Polyline {
                layer,
                pts,
                closed: true,
                color_idx,
                block_instance: ctx.block_instance,
            },
            peri,
            closed_info,
            ctx,
        );
    }

    /// 多段线（含 bulge 弧段）：弧段采样为折线点（每 ≤5° 一点），
    /// 闭合面积 = 顶点鞋带面积 + Σ ½r²(θ−sinθ)·det（弧段修正，
    /// 非均匀缩放下椭圆弧段面积同样按行列式缩放，精确）；
    /// 周长相似变换下用弧长精确值，否则用采样折线长。
    #[allow(clippy::too_many_arguments)]
    fn emit_polyline(
        &mut self,
        vertices: &[(f64, f64, f64)],
        closed: bool,
        layer: String,
        color_idx: i16,
        ctx: &EmitCtx,
        local: Affine,
    ) {
        if vertices.len() < 2 {
            self.diag.geometry_count += 1;
            return;
        }
        let n = vertices.len();
        let seg_count = if closed { n } else { n - 1 };
        let mut pts: Vec<(f64, f64)> = Vec::new();
        let mut area_correction_local = 0.0f64;
        let mut exact_peri_local = 0.0f64;
        for i in 0..seg_count {
            let (x1, y1, bulge) = vertices[i];
            let (x2, y2, _) = vertices[(i + 1) % n];
            pts.push(local.apply(x1, y1));
            let chord = ((x2 - x1).powi(2) + (y2 - y1).powi(2)).sqrt();
            if bulge.abs() < 1e-12 || chord < 1e-12 {
                exact_peri_local += chord;
                continue;
            }
            // bulge = tan(θ/4)，θ 为带符号扫掠角（正=逆时针）；
            // 圆心在弦中点左侧法向 (弦/2)/tan(θ/2) 处。
            let sweep = 4.0 * bulge.atan();
            let (dx, dy) = (x2 - x1, y2 - y1);
            let normal = (-dy / chord, dx / chord);
            let center_offset = (chord / 2.0) / (sweep / 2.0).tan();
            let center = (
                (x1 + x2) / 2.0 + normal.0 * center_offset,
                (y1 + y2) / 2.0 + normal.1 * center_offset,
            );
            let r = ((x1 - center.0).powi(2) + (y1 - center.1).powi(2)).sqrt();
            area_correction_local += 0.5 * r * r * (sweep - sweep.sin());
            exact_peri_local += r * sweep.abs();
            let steps = ((sweep.abs().to_degrees() / 5.0).ceil() as usize).clamp(4, 72);
            let a0 = (y1 - center.1).atan2(x1 - center.0);
            for k in 1..steps {
                let ang = a0 + sweep * k as f64 / steps as f64;
                pts.push(local.apply(center.0 + r * ang.cos(), center.1 + r * ang.sin()));
            }
        }
        if !closed {
            let (lx, ly, _) = vertices[n - 1];
            pts.push(local.apply(lx, ly));
        }
        let peri = match local.similarity_scale() {
            Some(s) => exact_peri_local * s,
            None => calc_poly_metrics(&pts, closed).0,
        };
        let closed_info = if closed {
            // 顶点（未采样）鞋带带符号面积 + 弧段修正
            let world_vertices: Vec<(f64, f64)> = vertices
                .iter()
                .map(|&(x, y, _)| local.apply(x, y))
                .collect();
            let mut s = 0.0;
            for i in 0..n {
                let (x1, y1) = world_vertices[i];
                let (x2, y2) = world_vertices[(i + 1) % n];
                s += x1 * y2 - x2 * y1;
            }
            let area = (s / 2.0 + area_correction_local * local.det()).abs();
            Some((area, peri, polygon_centroid(&pts), points_bounds(&pts)))
        } else {
            None
        };
        self.add_primitive(
            CadPrimitive::Polyline {
                layer,
                pts,
                closed,
                color_idx,
                block_instance: ctx.block_instance,
            },
            peri,
            closed_info,
            ctx,
        );
    }

    /// 圆/弧/椭圆统一发射：参数曲线 p(t)=C+U·cos t+V·sin t（U/V 为
    /// 变换后的半轴向量）。相似变换→Circle/Arc（镜像 det<0 时弧
    /// 起止角交换）；否则采样折线，闭合面积 π|U×V| 精确。
    #[allow(clippy::too_many_arguments)]
    fn emit_conic(
        &mut self,
        center: (f64, f64),
        axis_u: (f64, f64),
        axis_v: (f64, f64),
        start: f64,
        end: f64,
        full: bool,
        layer: String,
        color_idx: i16,
        ctx: &EmitCtx,
    ) {
        let c = ctx.affine.apply(center.0, center.1);
        let u = ctx.affine.apply_vec(axis_u.0, axis_u.1);
        let v = ctx.affine.apply_vec(axis_v.0, axis_v.1);
        let lu = (u.0 * u.0 + u.1 * u.1).sqrt();
        let lv = (v.0 * v.0 + v.1 * v.1).sqrt();
        let sweep = end - start;
        if lu <= 1e-12 || lv <= 1e-12 {
            self.diag.geometry_count += 1;
            return;
        }
        let dot = u.0 * v.0 + u.1 * v.1;
        let is_circle = (lu - lv).abs() <= 1e-7 * lu.max(lv) && dot.abs() <= 1e-7 * lu * lv;
        if is_circle {
            let r = lu;
            if full {
                let peri = 2.0 * std::f64::consts::PI * r;
                let area = std::f64::consts::PI * r * r;
                self.add_primitive(
                    CadPrimitive::Circle {
                        layer: layer.clone(),
                        cx: c.0,
                        cy: c.1,
                        r,
                        color_idx,
                        block_instance: ctx.block_instance,
                    },
                    peri,
                    Some((area, peri, c, (c.0 - r, c.1 - r, c.0 + r, c.1 + r))),
                    ctx,
                );
            } else {
                let pt = |t: f64| {
                    (
                        c.0 + u.0 * t.cos() + v.0 * t.sin(),
                        c.1 + u.1 * t.cos() + v.1 * t.sin(),
                    )
                };
                let (sx, sy) = pt(start);
                let (ex, ey) = pt(end);
                let start_deg = (sy - c.1).atan2(sx - c.0).to_degrees();
                let end_deg = (ey - c.1).atan2(ex - c.0).to_degrees();
                // 镜像（det<0）使弧向反转：交换起止角保持点集不变
                let (start_deg, end_deg) = if ctx.affine.det() < 0.0 {
                    (end_deg, start_deg)
                } else {
                    (start_deg, end_deg)
                };
                self.add_primitive(
                    CadPrimitive::Arc {
                        layer,
                        cx: c.0,
                        cy: c.1,
                        r,
                        start_deg,
                        end_deg,
                        color_idx,
                        block_instance: ctx.block_instance,
                    },
                    r * sweep.abs(),
                    None,
                    ctx,
                );
            }
            return;
        }
        // 椭圆（或非均匀缩放的圆/弧）：采样折线
        let steps = ((sweep.abs().to_degrees() / 5.0).ceil() as usize).clamp(8, 72);
        let mut pts: Vec<(f64, f64)> = Vec::with_capacity(steps + 1);
        for k in 0..steps {
            let t = start + sweep * k as f64 / steps as f64;
            pts.push((
                c.0 + u.0 * t.cos() + v.0 * t.sin(),
                c.1 + u.1 * t.cos() + v.1 * t.sin(),
            ));
        }
        if !full {
            pts.push((
                c.0 + u.0 * end.cos() + v.0 * end.sin(),
                c.1 + u.1 * end.cos() + v.1 * end.sin(),
            ));
        }
        let peri = calc_poly_metrics(&pts, full).0;
        let closed_info = if full {
            let area = std::f64::consts::PI * (u.0 * v.1 - u.1 * v.0).abs();
            // 椭圆精确范围：半宽 √(Ux²+Vx²)，半高 √(Uy²+Vy²)
            let hw = (u.0 * u.0 + v.0 * v.0).sqrt();
            let hh = (u.1 * u.1 + v.1 * v.1).sqrt();
            Some((area, peri, c, (c.0 - hw, c.1 - hh, c.0 + hw, c.1 + hh)))
        } else {
            None
        };
        self.add_primitive(
            CadPrimitive::Polyline {
                layer,
                pts,
                closed: full,
                color_idx,
                block_instance: ctx.block_instance,
            },
            peri,
            closed_info,
            ctx,
        );
    }

    /// INSERT：登记每个实例（阵列每元素一个、嵌套亦登记），
    /// block_counts 按实例累计，再递归展开块内实体。
    fn emit_insert(
        &mut self,
        ins: &dxf::entities::Insert,
        layer: String,
        color_idx: i16,
        ctx: &EmitCtx,
    ) {
        let cols = i64::from(ins.column_count).max(1);
        let rows = i64::from(ins.row_count).max(1);
        let depth = ctx.depth + 1;
        let block = self.blocks.get(&ins.name.to_ascii_uppercase()).copied();
        let scale_ok = ins.x_scale_factor.is_finite()
            && ins.y_scale_factor.is_finite()
            && ins.x_scale_factor != 0.0
            && ins.y_scale_factor != 0.0
            && ins.location.x.is_finite()
            && ins.location.y.is_finite();
        let mut first_instance: Option<usize> = None;

        for row in 0..rows {
            for col in 0..cols {
                if self.block_instances.len() >= MAX_BLOCK_INSTANCES {
                    self.diag.skipped_block_expansion_limit_count += 1;
                    continue;
                }
                let offset = array_offset(ins, col, row);
                let (wx, wy) = ctx
                    .affine
                    .apply(ins.location.x + offset.0, ins.location.y + offset.1);
                let instance_id = self.block_instances.len();
                self.block_instances.push(BlockInstance {
                    layer: layer.clone(),
                    name: ins.name.clone(),
                    x: wx,
                    y: wy,
                    parent_instance: ctx.block_instance,
                    depth,
                });
                if first_instance.is_none() {
                    first_instance = Some(instance_id);
                }
                self.diag.block_count += 1;
                self.expand_pt(wx, wy);
                {
                    let stat = self.stat_mut(&layer);
                    stat.entity_count += 1;
                    *stat.block_counts.entry(ins.name.clone()).or_insert(0) += 1;
                }

                let Some(block) = block else {
                    self.diag.unresolved_block_count += 1;
                    continue;
                };
                if !scale_ok {
                    self.diag.unresolved_block_count += 1;
                    continue;
                }
                if depth > MAX_BLOCK_EXPAND_DEPTH {
                    self.diag.skipped_block_depth_count += 1;
                    continue;
                }
                if self.primitives.len() >= MAX_EXPANDED_PRIMITIVES {
                    self.diag.skipped_block_expansion_limit_count += 1;
                    continue;
                }
                let child = EmitCtx {
                    affine: ctx.affine.compose(insert_affine(
                        ins,
                        (block.base_point.x, block.base_point.y),
                        offset,
                    )),
                    inherited_layer: Some(layer.clone()),
                    inherited_color: Some(color_idx),
                    block_instance: Some(instance_id),
                    depth,
                };
                // 块实体借用与 self 可变借用分离：block 为 &'a 引用
                for entity in &block.entities {
                    self.emit_entity(entity, &child);
                }
            }
        }

        // INSERT 属性文字：坐标在包含空间（顶层即模型空间），
        // 归属首个阵列实例；不可见属性跳过。
        for attr in ins.attributes() {
            if attr.is_invisible() {
                continue;
            }
            let (x, y) = ocs_point(ctx.affine, attr.location.x, attr.location.y, attr.normal.z);
            let attr_ctx = EmitCtx {
                block_instance: first_instance,
                ..ctx.clone()
            };
            self.stat_mut(&layer).entity_count += 1;
            self.add_text(layer.clone(), &attr.value, x, y, &attr_ctx);
        }
    }

    /// 顶层入口：发射全部 ENTITIES 实体。
    pub(crate) fn emit_top_level(&mut self, drawing: &'a Drawing) -> usize {
        let ctx = EmitCtx::top();
        let mut raw_count = 0usize;
        for entity in drawing.entities() {
            raw_count += 1;
            self.emit_entity(entity, &ctx);
        }
        raw_count
    }
}

#[derive(Debug, Clone, Copy)]
enum LayerSkip {
    Frozen,
    Off,
}

/// OCS 点（TEXT/ATTRIB/ATTDEF 插入点）到模型空间：normal −z 时 x 翻转。
fn ocs_point(affine: Affine, x: f64, y: f64, normal_z: f64) -> (f64, f64) {
    let x = if normal_z < 0.0 { -x } else { x };
    affine.apply(x, y)
}

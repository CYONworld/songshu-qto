//! beta.17 评审步骤7：分幅框选 + 复核着色（未认领墙线标红）。
//!
//! 一个 DWG 常并排放多层平面和详图，全部一起算量会串楼层。本模块：
//! - `detect_sheet_frames`：按图框自动分幅——找大尺寸轴对齐闭合矩形
//!   （图框层优先），双层图框取内框；无图框时退回空间聚类（图元
//!   包围盒扩张后连通域），相距远的平面图各自成幅。
//! - `classify_sheet_kind`：判一幅是平面图（可算量）还是封面/说明/
//!   立面/详图等排除幅——先看幅内图名文字，无图名时按墙线总长与
//!   文字密度兜底；`detect_sheet_frames` 的分幅名带分类后缀
//!   （「平面图幅1」「排除幅1(设计说明)」），算量入口据此跳过排除幅。
//! - `filter_doc_to_scope`：把图纸裁到选定分幅范围（图元/闭合环/
//!   图块实例/文字按中心在框内保留，图块实例索引重映射），几何识别
//!   与自动算量只跑裁后图纸，即「算量只算选定范围」。
//! - `unclaimed_wall_primitives`：墙图层线条中没有被任何墙候选
//!   中心线认领的图元下标，画布标红供复核（漏认一眼可见，评审
//!   步骤7复核着色）。认领判据：线段中点到某墙候选中心线段的
//!   距离 ≤ 墙厚/2+容差，且投影落在线段范围内（放宽端部）。
//!
//! 坐标均为图纸原始坐标；尺寸阈值经 `doc.scale` 换算为米制判读。

use crate::geometry::{GeoCandidate, GeoKind};
use crate::{CadDocument, CadPrimitive, ComponentCategory, classify_layer_category};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

/// 分幅来源：图框自动识别 / 空间聚类 / 用户画布框选。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SheetScopeSource {
    AutoFrame,
    Cluster,
    Manual,
}

impl SheetScopeSource {
    pub fn label(&self) -> &'static str {
        match self {
            Self::AutoFrame => "图框分幅",
            Self::Cluster => "自动聚类",
            Self::Manual => "框选",
        }
    }
    /// 由持久化标签恢复来源（.gcsp 里 SheetScopeRecord.source 存中文
    /// 标签，同 AssignKind::from_label 的解耦方式）；未知/空标签按框选
    /// 处理——范围仍有效，只是来源说明退化，不丢分幅。
    pub fn from_label(label: &str) -> Self {
        match label.trim() {
            "图框分幅" => Self::AutoFrame,
            "自动聚类" => Self::Cluster,
            _ => Self::Manual,
        }
    }
}

/// 一个分幅范围（图纸原始坐标 bounds = min_x, min_y, max_x, max_y）。
/// `floor`/`storey_height_m` 为用户给该幅指定的楼层与层高，自动
/// 算量时覆盖图纸楼层与工程参数层高；未指定时为空/None 沿用全局。
/// `floor_count`（beta.29）为该幅代表的标准层层数（同一平面重复
/// 楼层数，算量按此倍乘），未指定为 None（按 1 层）；旧数据无此
/// 字段时 serde 默认 None。
/// 持久化：随所属图纸存入 .gcsp（core 的 SheetScopeRecord，app 层转换）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SheetScope {
    pub name: String,
    pub bounds: (f64, f64, f64, f64),
    #[serde(default)]
    pub floor: String,
    #[serde(default)]
    pub storey_height_m: Option<f64>,
    /// 该幅代表的标准层层数（beta.29，见结构体文档）；None 按 1 层
    #[serde(default)]
    pub floor_count: Option<u32>,
    pub source: SheetScopeSource,
}

impl SheetScope {
    pub fn manual(name: String, bounds: (f64, f64, f64, f64)) -> Self {
        Self {
            name,
            bounds: normalize_bounds(bounds),
            floor: String::new(),
            storey_height_m: None,
            floor_count: None,
            source: SheetScopeSource::Manual,
        }
    }
    pub fn width_m(&self, scale: f64) -> f64 {
        (self.bounds.2 - self.bounds.0).abs() * scale
    }
    pub fn height_m(&self, scale: f64) -> f64 {
        (self.bounds.3 - self.bounds.1).abs() * scale
    }
    pub fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.bounds.0 && x <= self.bounds.2 && y >= self.bounds.1 && y <= self.bounds.3
    }
}

/// 分幅类别：平面图（可算量）/ 排除幅（封面、说明、立面、详图等
/// 不参与平面算量）/ 未知（无图名且几何特征不明显，待用户确认）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SheetKind {
    Plan,
    Excluded,
    Unknown,
}

impl SheetKind {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Plan => "平面图",
            Self::Excluded => "排除",
            Self::Unknown => "未知",
        }
    }
}

/// 无图名兜底判据（米制，见 `classify_sheet_kind`）：
/// 墙线总长 ≥ 幅周长 × 此倍数 → 平面图（真平面双线墙总长通常为
/// 周长数倍）；墙线总长 < 幅周长 × 0.5 且文字密集 → 排除幅。
const PLAN_WALL_PERIMETER_RATIO: f64 = 1.2;
const EXCLUDED_MAX_WALL_PERIMETER_RATIO: f64 = 0.5;

/// 分类明细：`tag` 为命名用的短标签（如「设计说明」「文字密集」），
/// `reason` 为给用户看的判据说明。
struct SheetClassDetail {
    kind: SheetKind,
    tag: String,
    reason: String,
}

/// 判一幅的类别，返回（类别, 判据说明）。
///
/// 先看幅内文字图名（去空白后匹配，容「一 层 平 面 图」式图名）：
/// - 含「封面/设计说明/目录」且为标题式文字（短文本或关键词靠前、
///   非「详见…」引用）→ 直接排除——目录/说明幅里罗列、提及的
///   「平面图」字样不能反判为平面；
/// - 其余按标题权重取最强命中（不累加注脚）：「平面图/楼层平面」记平面分，
///   「图例/立面图/剖面图/详图/大样」记排除分，单独的「说明」
///   只记弱排除分（平面图上常带说明注脚与图例框，同分时平面
///   优先）；长正文、「见…」引用式提及与注释句（如「8、楼梯及
///   核心筒与大样有冲突时，以大样为准。」）只记弱分（beta.27
///   降权：注释含「大样」不是图名，不得误排平面图）；
/// - 图名优先：强图名（≥2 分）直接定类；只有弱分命中时不凭
///   注释定类，交几何兜底（墙线密集仍判平面图）。
///
/// 无图名命中时几何兜底：墙图层线总长（米）与幅周长之比高
/// （≥1.2）→ 平面图；墙线少（比 <0.5）且文字密集（≥10 条或
/// ≥300 字、且字密度 ≥0.5 字/m²）→ 排除幅；其余为未知。
pub fn classify_sheet_kind(doc: &CadDocument, scope: &SheetScope) -> (SheetKind, String) {
    let d = classify_sheet_detail(doc, scope);
    (d.kind, d.reason)
}

fn classify_sheet_detail(doc: &CadDocument, scope: &SheetScope) -> SheetClassDetail {
    // 决定性排除图名：这类幅面本身会罗列/提及平面图名，必须压过平面分
    const DECISIVE_EXCLUDED: [&str; 4] = ["封面", "设计说明", "图纸目录", "目录"];
    const PLAN_KEYWORDS: [&str; 2] = ["平面图", "楼层平面"];
    const EXCLUDED_KEYWORDS: [&str; 5] = ["图例", "立面图", "剖面图", "详图", "大样"];

    let texts: Vec<String> = doc
        .text_items
        .iter()
        .filter(|t| scope.contains(t.x, t.y))
        .map(|t| t.text.chars().filter(|c| !c.is_whitespace()).collect())
        .filter(|t: &String| !t.is_empty())
        .collect();

    // 关键词在文本中的字符位置；引用式提及（关键词前有「见」，
    // 如「详见设计说明」「平面位置见一层平面图」）不算本幅图名
    let keyword_pos = |text: &str, kw: &str| -> Option<(usize, bool)> {
        let byte = text.find(kw)?;
        let pos = text[..byte].chars().count();
        let is_reference = text[..byte].contains('见');
        Some((pos, is_reference))
    };
    // 注释句判定（beta.27）：编号条文、句读、引用/为准式表述
    // 是注释不是图名——真图「8、楼梯及核心筒与大样有冲突时，
    // 以大样为准。」曾把平面图误排为排除幅(大样)
    let is_annotation_sentence = |text: &str| -> bool {
        let starts_enumerated = {
            let mut chars = text.chars();
            matches!(chars.next(), Some(c) if c.is_ascii_digit())
                && matches!(chars.next(), Some('、' | '.' | ')' | '）'))
        };
        starts_enumerated
            || text.contains('。')
            || text.contains('；')
            || text.contains(';')
            || text.contains('见')
            || text.contains("为准")
            || text.contains("参见")
            || text.contains("参考")
            || text.contains("另详")
            || text.contains("另出图")
            || text.starts_with("注:")
            || text.starts_with("注：")
    };
    // 标题式命中记 3 分（短文本，或长 MTEXT 里关键词靠前如
    // 「设计说明一、工程概况…」），正文/引用/注释句只记 1 分
    let weight = |text: &str, pos: usize, is_reference: bool| -> i32 {
        if is_reference || is_annotation_sentence(text) {
            1
        } else if text.chars().count() <= 24 || pos <= 8 {
            3
        } else {
            1
        }
    };

    for text in &texts {
        for kw in DECISIVE_EXCLUDED {
            if let Some((pos, is_reference)) = keyword_pos(text, kw) {
                if !is_reference
                    && !is_annotation_sentence(text)
                    && (text.chars().count() <= 30 || pos <= 8)
                {
                    return SheetClassDetail {
                        kind: SheetKind::Excluded,
                        tag: kw.to_string(),
                        reason: format!("图名含「{kw}」：{}", snippet(text)),
                    };
                }
            }
        }
    }

    // 取最强单条图名命中、不累加：平面图常同时带「说明」注脚与
    // 「图例」框，累加会把真平面误排；同分时平面优先（幅内确有
    // 平面图名即按可算量处理）
    let mut plan_score = 0i32;
    let mut excluded_score = 0i32;
    let mut plan_hit: Option<(&str, &str)> = None;
    let mut excluded_hit: Option<(&str, &str)> = None;
    for text in &texts {
        for kw in PLAN_KEYWORDS {
            if let Some((pos, is_reference)) = keyword_pos(text, kw) {
                let w = weight(text, pos, is_reference);
                if w > plan_score {
                    plan_score = w;
                    plan_hit = Some((kw, text));
                }
                break;
            }
        }
        let mut hit_excluded = false;
        for kw in EXCLUDED_KEYWORDS {
            if let Some((pos, is_reference)) = keyword_pos(text, kw) {
                let w = weight(text, pos, is_reference);
                if w > excluded_score {
                    excluded_score = w;
                    excluded_hit = Some((kw, text));
                }
                hit_excluded = true;
                break;
            }
        }
        if !hit_excluded {
            // 单独「说明」：标题式记 2 分（压不过平面图名 3 分，
            // 平面图带说明注脚不误排），正文提及记 1 分
            if let Some((_pos, is_reference)) = keyword_pos(text, "说明") {
                let w =
                    if !is_reference && !is_annotation_sentence(text) && text.chars().count() <= 12
                    {
                        2
                    } else {
                        1
                    };
                if w > excluded_score {
                    excluded_score = w;
                    excluded_hit = Some(("说明", text));
                }
            }
        }
    }
    // 图名优先：强图名（≥2 分）直接定类，同分平面优先；
    // 只有弱分（注释/引用式提及）时不凭注释定类，交下方
    // 几何兜底——注释含「大样」的真平面靠墙线密集判回平面
    if plan_score >= 2 && plan_score >= excluded_score {
        let (kw, text) = plan_hit.unwrap();
        return SheetClassDetail {
            kind: SheetKind::Plan,
            tag: kw.to_string(),
            reason: format!("图名含「{kw}」：{}", snippet(text)),
        };
    }
    if excluded_score >= 2 && excluded_score > plan_score {
        let (kw, text) = excluded_hit.unwrap();
        return SheetClassDetail {
            kind: SheetKind::Excluded,
            tag: kw.to_string(),
            reason: format!("图名含「{kw}」：{}", snippet(text)),
        };
    }
    let weak_note = match (plan_hit, excluded_hit) {
        (_, Some((kw, text))) if excluded_score > 0 => {
            format!("注释/引用提及「{kw}」已降权（非图名）：{}；", snippet(text))
        }
        (Some((kw, text)), _) if plan_score > 0 => {
            format!("注释/引用提及「{kw}」已降权（非图名）：{}；", snippet(text))
        }
        _ => String::new(),
    };

    // 无图名：几何兜底——墙线总长/密度 vs 文字密度
    let scale = if doc.scale.is_finite() && doc.scale > 0.0 {
        doc.scale
    } else {
        0.001
    };
    let (w_m, h_m) = (scope.width_m(scale), scope.height_m(scale));
    let perimeter_m = 2.0 * (w_m + h_m);
    let area_m2 = w_m * h_m;
    if perimeter_m <= 0.0 || area_m2 <= 0.0 {
        return SheetClassDetail {
            kind: SheetKind::Unknown,
            tag: "尺寸异常".into(),
            reason: "幅面尺寸异常，无法判读".into(),
        };
    }
    let wall_len_m: f64 = doc
        .primitives
        .iter()
        .filter(|p| classify_layer_category(p.layer()).is_wall())
        .filter(|p| {
            prim_center(p)
                .map(|(x, y)| scope.contains(x, y))
                .unwrap_or(false)
        })
        .map(|p| prim_length_raw(p) * scale)
        .sum();
    let wall_ratio = wall_len_m / perimeter_m;
    let text_count = texts.len();
    let text_chars: usize = texts.iter().map(|t| t.chars().count()).sum();
    let text_density = text_chars as f64 / area_m2;
    let metrics = format!(
        "{weak_note}无强图名：墙线总长{wall_len_m:.1}m（为幅周长{wall_ratio:.2}倍、{:.2}m/m²），文字{text_count}条{text_chars}字（{text_density:.2}字/m²）",
        wall_len_m / area_m2
    );
    if wall_ratio >= PLAN_WALL_PERIMETER_RATIO {
        SheetClassDetail {
            kind: SheetKind::Plan,
            tag: "墙线密集".into(),
            reason: metrics,
        }
    } else if wall_ratio < EXCLUDED_MAX_WALL_PERIMETER_RATIO
        && text_chars >= 100
        && (text_count >= 10 || text_chars >= 300)
        && text_density >= 0.5
    {
        SheetClassDetail {
            kind: SheetKind::Excluded,
            tag: "文字密集".into(),
            reason: metrics,
        }
    } else {
        SheetClassDetail {
            kind: SheetKind::Unknown,
            tag: "待确认".into(),
            reason: metrics,
        }
    }
}

/// 图名片段（判据说明用，截断防长正文刷屏）。
fn snippet(text: &str) -> String {
    let mut s: String = text.chars().take(24).collect();
    if text.chars().count() > 24 {
        s.push('…');
    }
    format!("「{s}」")
}

/// 图元线长（图纸原始单位）：线/多段线按折线长，圆按周长，弧按
/// 半周长粗估（墙层弧线少见，只影响兜底判据的量级）。
fn prim_length_raw(p: &CadPrimitive) -> f64 {
    match p {
        CadPrimitive::Line { x1, y1, x2, y2, .. } => ((x2 - x1).powi(2) + (y2 - y1).powi(2)).sqrt(),
        CadPrimitive::Polyline { pts, closed, .. } => {
            let mut len: f64 = pts
                .windows(2)
                .map(|w| ((w[1].0 - w[0].0).powi(2) + (w[1].1 - w[0].1).powi(2)).sqrt())
                .sum();
            if *closed && pts.len() >= 3 {
                let (a, b) = (pts[pts.len() - 1], pts[0]);
                len += ((b.0 - a.0).powi(2) + (b.1 - a.1).powi(2)).sqrt();
            }
            len
        }
        CadPrimitive::Circle { r, .. } => 2.0 * std::f64::consts::PI * r.abs(),
        CadPrimitive::Arc { r, .. } => std::f64::consts::PI * r.abs(),
    }
}

pub fn normalize_bounds(b: (f64, f64, f64, f64)) -> (f64, f64, f64, f64) {
    (b.0.min(b.2), b.1.min(b.3), b.0.max(b.2), b.1.max(b.3))
}

fn prim_bbox(p: &CadPrimitive) -> Option<(f64, f64, f64, f64)> {
    let bb = match p {
        CadPrimitive::Line { x1, y1, x2, y2, .. } => {
            (x1.min(*x2), y1.min(*y2), x1.max(*x2), y1.max(*y2))
        }
        CadPrimitive::Polyline { pts, .. } => {
            if pts.is_empty() {
                return None;
            }
            let mut bb = (
                f64::INFINITY,
                f64::INFINITY,
                f64::NEG_INFINITY,
                f64::NEG_INFINITY,
            );
            for &(x, y) in pts {
                bb.0 = bb.0.min(x);
                bb.1 = bb.1.min(y);
                bb.2 = bb.2.max(x);
                bb.3 = bb.3.max(y);
            }
            bb
        }
        CadPrimitive::Circle { cx, cy, r, .. } | CadPrimitive::Arc { cx, cy, r, .. } => {
            let r = r.abs();
            (cx - r, cy - r, cx + r, cy + r)
        }
    };
    [bb.0, bb.1, bb.2, bb.3]
        .iter()
        .all(|v| v.is_finite())
        .then_some(bb)
}

fn prim_center(p: &CadPrimitive) -> Option<(f64, f64)> {
    prim_bbox(p).map(|b| ((b.0 + b.2) * 0.5, (b.1 + b.3) * 0.5))
}

/// 闭合多段线是否为轴对齐矩形（顶点都在包围盒四边上）。
fn is_axis_rect(pts: &[(f64, f64)], bb: (f64, f64, f64, f64)) -> bool {
    if pts.len() < 4 {
        return false;
    }
    let tol = ((bb.2 - bb.0).abs().max((bb.3 - bb.1).abs()) * 0.01).max(1e-6);
    pts.iter().all(|&(x, y)| {
        (x - bb.0).abs() <= tol
            || (x - bb.2).abs() <= tol
            || (y - bb.1).abs() <= tol
            || (y - bb.3).abs() <= tol
    })
}

fn is_frame_layer(layer: &str) -> bool {
    let up = layer.to_ascii_uppercase();
    layer.contains("图框")
        || layer.contains("图签")
        || up.contains("FRAME")
        || up.contains("TITLE")
        || up.contains("BORDER")
}

/// 按图框自动分幅：大尺寸轴对齐闭合矩形即一幅。
/// 判据（米制）：宽 4–300m、高 3–300m、长宽比 0.3–3.5，且面积
/// 不小于全图主体面积的 4%（滤掉房间/家具矩形）；图框层矩形
/// 放宽面积下限到 1%。双层图框（外框套内框、尺寸接近）取内框。
/// 找不到图框时退回空间聚类；聚类也只有一簇时返回空（整图一幅，
/// 无需分幅）。
pub fn detect_sheet_frames(doc: &CadDocument) -> Vec<SheetScope> {
    let scale = if doc.scale.is_finite() && doc.scale > 0.0 {
        doc.scale
    } else {
        0.001
    };
    let view = doc.effective_view_bounds();
    let view_area_m2 = ((view.2 - view.0).abs() * scale) * ((view.3 - view.1).abs() * scale);
    let mut frames: Vec<(f64, f64, f64, f64)> = Vec::new();
    for prim in &doc.primitives {
        let CadPrimitive::Polyline {
            layer,
            pts,
            closed: true,
            ..
        } = prim
        else {
            continue;
        };
        let Some(bb) = prim_bbox(prim) else { continue };
        let w_m = (bb.2 - bb.0).abs() * scale;
        let h_m = (bb.3 - bb.1).abs() * scale;
        if !(4.0..=300.0).contains(&w_m) || !(3.0..=300.0).contains(&h_m) {
            continue;
        }
        let ratio = w_m / h_m.max(1e-9);
        if !(0.3..=3.5).contains(&ratio) || !is_axis_rect(pts, bb) {
            continue;
        }
        let min_frac = if is_frame_layer(layer) { 0.01 } else { 0.04 };
        if view_area_m2 > 0.0 && w_m * h_m < view_area_m2 * min_frac {
            continue;
        }
        frames.push(normalize_bounds(bb));
    }
    // 去重：几乎同框只留一个；外框套内框（内框面积≥外框 70%）取内框
    frames.sort_by(|a, b| {
        let area = |r: &(f64, f64, f64, f64)| (r.2 - r.0).abs() * (r.3 - r.1).abs();
        area(a)
            .partial_cmp(&area(b))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut kept: Vec<(f64, f64, f64, f64)> = Vec::new();
    for f in frames {
        let area_f = (f.2 - f.0).abs() * (f.3 - f.1).abs();
        let dup = kept.iter().any(|k| {
            let area_k = (k.2 - k.0).abs() * (k.3 - k.1).abs();
            let inter =
                (f.2.min(k.2) - f.0.max(k.0)).max(0.0) * (f.3.min(k.3) - f.1.max(k.1)).max(0.0);
            inter > 0.9 * area_f.min(area_k)
        });
        if !dup {
            kept.push(f);
        }
    }
    if kept.len() >= 2 {
        return name_scopes(doc, kept, SheetScopeSource::AutoFrame);
    }
    // 无图框（或只有一幅）：空间聚类找并排平面
    let clusters = cluster_scopes(doc, scale);
    if clusters.len() >= 2 {
        return name_scopes(doc, clusters, SheetScopeSource::Cluster);
    }
    if kept.len() == 1 {
        return name_scopes(doc, kept, SheetScopeSource::AutoFrame);
    }
    Vec::new()
}

/// 按阅读顺序排序并命名：名称带分类后缀（平面图幅N /
/// 排除幅N(标签) / 未知幅N，N 为同类序号），算量入口与用户
/// 一眼能分清哪幅可算、哪幅应跳过。
fn name_scopes(
    doc: &CadDocument,
    mut bounds_list: Vec<(f64, f64, f64, f64)>,
    source: SheetScopeSource,
) -> Vec<SheetScope> {
    // 阅读顺序：先上后下（y 大在前）、同行先左后右
    bounds_list.sort_by(|a, b| {
        let row =
            |r: &(f64, f64, f64, f64)| ((r.1 + r.3) * 0.5 / ((r.3 - r.1).abs().max(1.0))).round();
        row(b)
            .partial_cmp(&row(a))
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal))
    });
    let (mut plan_n, mut excluded_n, mut unknown_n) = (0usize, 0usize, 0usize);
    bounds_list
        .into_iter()
        .map(|bounds| {
            let mut scope = SheetScope {
                name: String::new(),
                bounds,
                floor: String::new(),
                storey_height_m: None,
                floor_count: None,
                source,
            };
            let detail = classify_sheet_detail(doc, &scope);
            scope.name = match detail.kind {
                SheetKind::Plan => {
                    plan_n += 1;
                    format!("平面图幅{plan_n}")
                }
                SheetKind::Excluded => {
                    excluded_n += 1;
                    format!("排除幅{excluded_n}({})", detail.tag)
                }
                SheetKind::Unknown => {
                    unknown_n += 1;
                    format!("未知幅{unknown_n}")
                }
            };
            scope
        })
        .collect()
}

/// 空间聚类：图元包围盒各向扩张 gap 后求连通域（并查集，网格粗筛）。
/// gap 取 3m（米制）：同层平面内图元间距远小于此，并排两层平面
/// 间距通常 >3m。簇图元数 <20 或跨度 <4m 的碎簇丢弃。
fn cluster_scopes(doc: &CadDocument, scale: f64) -> Vec<(f64, f64, f64, f64)> {
    let gap = 3.0 / scale;
    let boxes: Vec<(f64, f64, f64, f64)> = doc
        .primitives
        .iter()
        .filter(|p| classify_layer_category(p.layer()) != ComponentCategory::Annotation)
        .filter_map(prim_bbox)
        .collect();
    let n = boxes.len();
    if n < 40 {
        return Vec::new();
    }
    // 网格粗筛：格边 = gap，图元登记到其扩张包围盒覆盖的格子
    let cell = gap.max(1e-9);
    let mut grid: HashMap<(i64, i64), Vec<usize>> = HashMap::new();
    for (i, b) in boxes.iter().enumerate() {
        let x0 = ((b.0 - gap) / cell).floor() as i64;
        let x1 = ((b.2 + gap) / cell).floor() as i64;
        let y0 = ((b.1 - gap) / cell).floor() as i64;
        let y1 = ((b.3 + gap) / cell).floor() as i64;
        if (x1 - x0) * (y1 - y0) > 4096 {
            continue; // 超大图元（图框等）不参与聚类连接
        }
        for gx in x0..=x1 {
            for gy in y0..=y1 {
                grid.entry((gx, gy)).or_default().push(i);
            }
        }
    }
    let mut parent: Vec<usize> = (0..n).collect();
    fn find(parent: &mut [usize], mut i: usize) -> usize {
        while parent[i] != i {
            parent[i] = parent[parent[i]];
            i = parent[i];
        }
        i
    }
    for members in grid.values() {
        for &i in members {
            for &j in members {
                if i >= j {
                    continue;
                }
                let (a, b) = (boxes[i], boxes[j]);
                if a.0 - gap <= b.2 && b.0 - gap <= a.2 && a.1 - gap <= b.3 && b.1 - gap <= a.3 {
                    let (ri, rj) = (find(&mut parent, i), find(&mut parent, j));
                    if ri != rj {
                        parent[ri] = rj;
                    }
                }
            }
        }
    }
    let mut clusters: BTreeMap<usize, (usize, (f64, f64, f64, f64))> = BTreeMap::new();
    for (i, b) in boxes.iter().enumerate() {
        let root = find(&mut parent, i);
        let e = clusters.entry(root).or_insert((
            0,
            (
                f64::INFINITY,
                f64::INFINITY,
                f64::NEG_INFINITY,
                f64::NEG_INFINITY,
            ),
        ));
        e.0 += 1;
        e.1.0 = e.1.0.min(b.0);
        e.1.1 = e.1.1.min(b.1);
        e.1.2 = e.1.2.max(b.2);
        e.1.3 = e.1.3.max(b.3);
    }
    clusters
        .into_values()
        .filter(|(cnt, b)| {
            *cnt >= 20 && (b.2 - b.0).abs() * scale >= 4.0 && (b.3 - b.1).abs() * scale >= 3.0
        })
        .map(|(_, b)| b)
        .collect()
}

/// 把图纸裁到分幅范围：图元/文字/图块实例按中心在框内保留，
/// 图块实例索引重映射（展开图元的 block_instance 同步改写），
/// 图层统计按保留内容重算（闭合环按中心过滤、图块计数按实例重数）。
/// 底图不裁（坐标系不变，渲染仍衬全图，算量不依赖底图）。
pub fn filter_doc_to_scope(doc: &CadDocument, scope: &SheetScope) -> CadDocument {
    let mut out = doc.clone();
    // 图块实例先过滤并建旧->新索引映射
    let mut inst_map: HashMap<usize, usize> = HashMap::new();
    let mut instances = Vec::new();
    for (i, inst) in doc.block_instances.iter().enumerate() {
        if scope.contains(inst.x, inst.y) {
            inst_map.insert(i, instances.len());
            instances.push(inst.clone());
        }
    }
    for inst in &mut instances {
        inst.parent_instance = inst.parent_instance.and_then(|p| inst_map.get(&p).copied());
    }
    out.block_instances = instances;
    out.primitives = doc
        .primitives
        .iter()
        .filter(|p| {
            prim_center(p)
                .map(|(x, y)| scope.contains(x, y))
                .unwrap_or(false)
        })
        .cloned()
        .map(|mut p| {
            let mapped = p.block_instance().and_then(|i| inst_map.get(&i).copied());
            p.set_block_instance(mapped);
            p
        })
        .collect();
    out.text_items = doc
        .text_items
        .iter()
        .filter(|t| scope.contains(t.x, t.y))
        .cloned()
        .map(|mut t| {
            t.block_instance = t.block_instance.and_then(|i| inst_map.get(&i).copied());
            t
        })
        .collect();
    // 图层统计重算：闭合环过滤、图块计数按保留实例重数、实体数按图元重数
    let mut entity_count: HashMap<&str, usize> = HashMap::new();
    for p in &out.primitives {
        *entity_count.entry(p.layer()).or_default() += 1;
    }
    let mut block_counts: HashMap<&str, BTreeMap<String, usize>> = HashMap::new();
    for inst in &out.block_instances {
        *block_counts
            .entry(inst.layer.as_str())
            .or_default()
            .entry(inst.name.clone())
            .or_default() += 1;
    }
    for (lname, stat) in out.layers.iter_mut() {
        stat.closed_regions
            .retain(|r| scope.contains(r.center.0, r.center.1));
        for r in &mut stat.closed_regions {
            r.block_instance = r.block_instance.and_then(|i| inst_map.get(&i).copied());
        }
        stat.entity_count = entity_count.get(lname.as_str()).copied().unwrap_or(0);
        stat.block_counts = block_counts
            .get(lname.as_str())
            .cloned()
            .unwrap_or_default();
    }
    out.bounds = scope.bounds;
    out.view_bounds = Some(scope.bounds);
    out.note = format!(
        "{}（已按{}「{}」裁剪算量范围）",
        doc.note,
        scope.source.label(),
        scope.name
    );
    out
}

/// 未被认领的墙层线条图元下标（复核标红）：墙类别图层上的
/// Line/Polyline 线段，中点未被任何墙候选中心线覆盖即未认领。
/// 覆盖判据：中点到中心线段距离 ≤ max(墙厚/2, 0.05m)+0.03m，
/// 且投影参数在 [-0.1, 1.1]（端部放宽，容转角缺口）。
/// 无墙候选时全部墙线未认领（整层标红提示先识别）。
pub fn unclaimed_wall_primitives(doc: &CadDocument, candidates: &[GeoCandidate]) -> Vec<usize> {
    let scale = if doc.scale.is_finite() && doc.scale > 0.0 {
        doc.scale
    } else {
        0.001
    };
    let walls: Vec<((f64, f64), (f64, f64), f64)> = candidates
        .iter()
        .filter(|c| c.kind == GeoKind::Wall)
        .filter_map(|c| c.endpoints.map(|e| (e.0, e.1, c.width_m.max(0.1))))
        .collect();
    // beta.26 空间网格索引墙候选（格 2m）：旧版每墙图元遍历全部
    // 墙候选 O(P·W)，且 app 每帧 options 都重算；网格后只查邻格。
    let cell = 2.0 / scale;
    let mut grid: std::collections::HashMap<(i64, i64), Vec<usize>> =
        std::collections::HashMap::new();
    for (wi, &(wa, wb, thick_m)) in walls.iter().enumerate() {
        let tol = ((thick_m * 0.5).max(0.05) + 0.03) / scale;
        let (x0, x1) = (wa.0.min(wb.0) - tol, wa.0.max(wb.0) + tol);
        let (y0, y1) = (wa.1.min(wb.1) - tol, wa.1.max(wb.1) + tol);
        let (cx0, cx1) = ((x0 / cell).floor() as i64, (x1 / cell).floor() as i64);
        let (cy0, cy1) = ((y0 / cell).floor() as i64, (y1 / cell).floor() as i64);
        if (cx1 - cx0).abs() > 200 || (cy1 - cy0).abs() > 200 {
            continue; // 超长段不入网格，下方全表兜底单独查
        }
        for cx in cx0..=cx1 {
            for cy in cy0..=cy1 {
                grid.entry((cx, cy)).or_default().push(wi);
            }
        }
    }
    let long_walls: Vec<usize> = walls
        .iter()
        .enumerate()
        .filter(|(_, (wa, wb, _))| {
            ((wb.0 - wa.0).abs() / cell) > 200.0 || ((wb.1 - wa.1).abs() / cell) > 200.0
        })
        .map(|(i, _)| i)
        .collect();
    let mut out = Vec::new();
    for (i, prim) in doc.primitives.iter().enumerate() {
        if !classify_layer_category(prim.layer()).is_wall() {
            continue;
        }
        let segs: Vec<((f64, f64), (f64, f64))> = match prim {
            CadPrimitive::Line { x1, y1, x2, y2, .. } => vec![((*x1, *y1), (*x2, *y2))],
            CadPrimitive::Polyline { pts, closed, .. } => {
                let mut v: Vec<_> = pts.windows(2).map(|w| (w[0], w[1])).collect();
                if *closed && pts.len() >= 3 {
                    v.push((*pts.last().unwrap(), pts[0]));
                }
                v
            }
            _ => continue,
        };
        // 任一长线段未认领即整图元标红（短碎段 <0.3m 不判，防端头线噪声）
        let unclaimed = segs.iter().any(|&(a, b)| {
            let len_m = ((b.0 - a.0).powi(2) + (b.1 - a.1).powi(2)).sqrt() * scale;
            if len_m < 0.3 {
                return false;
            }
            let mid = ((a.0 + b.0) * 0.5, (a.1 + b.1) * 0.5);
            let key = ((mid.0 / cell).floor() as i64, (mid.1 / cell).floor() as i64);
            let claimed = |wi: &usize| {
                let (wa, wb, thick_m) = walls[*wi];
                let tol_raw = ((thick_m * 0.5).max(0.05) + 0.03) / scale;
                point_segment_claim(mid, wa, wb, tol_raw)
            };
            !(grid
                .get(&key)
                .map(|v| v.iter().any(claimed))
                .unwrap_or(false)
                || long_walls.iter().any(claimed))
        });
        if unclaimed {
            out.push(i);
        }
    }
    out
}

fn point_segment_claim(p: (f64, f64), a: (f64, f64), b: (f64, f64), tol: f64) -> bool {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len2 = dx * dx + dy * dy;
    if len2 <= 1e-12 {
        return false;
    }
    let t = ((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len2;
    if !(-0.1..=1.1).contains(&t) {
        return false;
    }
    let tc = t.clamp(0.0, 1.0);
    let (qx, qy) = (a.0 + dx * tc, a.1 + dy * tc);
    ((p.0 - qx).powi(2) + (p.1 - qy).powi(2)).sqrt() <= tol
}

/// beta.34 A7 图幅去重描述（app 层填楼栋/楼层/图名后判重）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SheetDedupInfo {
    /// 图幅下标（sheet_scopes 下标）
    pub index: usize,
    /// 楼栋标识（如 1-1#），未知为空
    pub building: String,
    /// 楼层标识（如 6-12F / 六至十二层归一后），未知为空
    pub floor: String,
    /// 图名/分幅名（归一前原文）
    pub name: String,
}

/// 图名归一：去空白、去尾部拷贝后缀（副本/copy/(1)/-1 等）与
/// 「平面图幅N」式自动编号——自动名本身不构成同名拷贝证据，
/// 归一后为空或只剩泛称时返回空（不判同名重复）。
fn normalize_sheet_name(name: &str) -> String {
    let mut t: String = name.chars().filter(|c| !c.is_whitespace()).collect();
    for suf in ["副本", "拷贝", "copy", "Copy", "COPY"] {
        if let Some(x) = t.strip_suffix(suf) {
            t = x.to_string();
        }
    }
    // 去尾部 (1)/（1）/-1/_1 拷贝序号
    loop {
        let trimmed = t.trim_end_matches(|c: char| c.is_ascii_digit());
        let base = trimmed.trim_end_matches(['(', '（', ')', '）', '-', '_']);
        if base.len() == t.len() || base.is_empty() {
            break;
        }
        // 只在确实去掉了数字/括号后缀时继续，且保留含中文/字母的主体
        if trimmed.len() == t.len() {
            break;
        }
        t = base.to_string();
    }
    if ["平面图幅", "图幅", "平面图", "排除幅", "未知幅", ""].contains(&t.as_str()) {
        return String::new();
    }
    t
}

/// beta.34 A7 重复组判定：返回重复组（每组下标列表，组内首幅为
/// 保留幅、其余为跳过幅）。判重键优先级：
/// 1. 楼栋+楼层都已知：同楼栋同楼层为一组；
/// 2. 楼层已知、楼栋未知：同楼层+同归一图名（图名非泛称）；
/// 3. 楼层未知：同归一图名（非泛称）为同名拷贝。
/// 不同楼栋同楼层不判重（两栋楼各一幅是正常）；楼层不同不判重。
pub fn duplicate_sheet_groups(infos_in: &[SheetDedupInfo]) -> Vec<Vec<usize>> {
    // 真图首幅图名文字缺失（楼层未知）但同栋已有 >=2 幅同楼层
    // 拷贝时，未知幅按该楼层参与判重（预览/结果明示跳过）；
    // 同栋已知楼层不唯一时不猜。
    let mut owned: Vec<SheetDedupInfo> = infos_in.to_vec();
    for i in 0..owned.len() {
        if !owned[i].floor.is_empty() || owned[i].building.is_empty() {
            continue;
        }
        let building = owned[i].building.clone();
        let known: Vec<&str> = owned
            .iter()
            .filter(|o| o.building == building && !o.floor.is_empty())
            .map(|o| o.floor.as_str())
            .collect();
        if known.len() >= 2 && known.iter().all(|f| *f == known[0]) {
            owned[i].floor = known[0].to_string();
        }
    }
    let infos: &[SheetDedupInfo] = &owned;
    let mut groups: Vec<Vec<usize>> = Vec::new();
    let mut assigned: Vec<bool> = vec![false; infos.len()];
    for i in 0..infos.len() {
        if assigned[i] {
            continue;
        }
        let mut group = vec![infos[i].index];
        assigned[i] = true;
        for j in (i + 1)..infos.len() {
            if assigned[j] {
                continue;
            }
            let (a, b) = (&infos[i], &infos[j]);
            let same_building = !a.building.is_empty() && a.building == b.building;
            let building_conflict =
                !a.building.is_empty() && !b.building.is_empty() && a.building != b.building;
            let same_floor = !a.floor.is_empty() && a.floor == b.floor;
            let floor_conflict = !a.floor.is_empty() && !b.floor.is_empty() && a.floor != b.floor;
            let (na, nb) = (normalize_sheet_name(&a.name), normalize_sheet_name(&b.name));
            let same_name = !na.is_empty() && na == nb;
            let dup = if building_conflict || floor_conflict {
                false
            } else if same_building && same_floor {
                true
            } else if same_floor && same_name {
                true
            } else {
                a.floor.is_empty() && b.floor.is_empty() && same_name
            };
            if dup {
                group.push(b.index);
                assigned[j] = true;
            }
        }
        if group.len() > 1 {
            groups.push(group);
        }
    }
    groups
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ImportDiagnostics, LayerStat};

    fn doc_with(prims: Vec<CadPrimitive>) -> CadDocument {
        let mut layers: BTreeMap<String, LayerStat> = BTreeMap::new();
        for p in &prims {
            layers
                .entry(p.layer().to_string())
                .or_insert_with(|| LayerStat {
                    layer_name: p.layer().to_string(),
                    visible: true,
                    ..Default::default()
                })
                .entity_count += 1;
        }
        CadDocument {
            display_name: "test".into(),
            source_sha256: String::new(),
            primitives: prims,
            layers,
            bounds: (0.0, 0.0, 40000.0, 20000.0),
            view_bounds: Some((0.0, 0.0, 40000.0, 20000.0)),
            raw_entity_count: 0,
            diagnostics: ImportDiagnostics::default(),
            note: String::new(),
            scale: 0.001,
            unit_source: Default::default(),
            unit_label: "mm".into(),
            insunits_code: None,
            block_instances: Vec::new(),
            text_items: Vec::new(),
            underlay: None,
        }
    }

    fn rect(layer: &str, x0: f64, y0: f64, x1: f64, y1: f64) -> CadPrimitive {
        CadPrimitive::Polyline {
            layer: layer.into(),
            pts: vec![(x0, y0), (x1, y0), (x1, y1), (x0, y1)],
            closed: true,
            color_idx: 7,
            block_instance: None,
        }
    }

    fn line(layer: &str, x1: f64, y1: f64, x2: f64, y2: f64) -> CadPrimitive {
        CadPrimitive::Line {
            layer: layer.into(),
            x1,
            y1,
            x2,
            y2,
            color_idx: 7,
            block_instance: None,
        }
    }

    #[test]
    fn two_frames_detected_inner_kept() {
        // 两幅并排平面，各带双层图框（外框+内框）
        let doc = doc_with(vec![
            rect("图框", 0.0, 0.0, 16000.0, 11000.0),
            rect("图框", 500.0, 500.0, 15500.0, 10500.0),
            rect("图框", 20000.0, 0.0, 36000.0, 11000.0),
            rect("图框", 20500.0, 500.0, 35500.0, 10500.0),
            line("WALL", 2000.0, 2000.0, 10000.0, 2000.0),
            line("WALL", 22000.0, 2000.0, 30000.0, 2000.0),
        ]);
        let scopes = detect_sheet_frames(&doc);
        assert_eq!(scopes.len(), 2, "{scopes:?}");
        assert_eq!(scopes[0].bounds.0, 500.0); // 内框
        assert_eq!(scopes[1].bounds.0, 20500.0);
        assert_eq!(scopes[0].source, SheetScopeSource::AutoFrame);
    }

    #[test]
    fn filter_scope_keeps_only_inside() {
        let doc = doc_with(vec![
            line("WALL", 2000.0, 2000.0, 10000.0, 2000.0),
            line("WALL", 22000.0, 2000.0, 30000.0, 2000.0),
        ]);
        let scope = SheetScope::manual("一层".into(), (0.0, 0.0, 16000.0, 11000.0));
        let out = filter_doc_to_scope(&doc, &scope);
        assert_eq!(out.primitives.len(), 1);
        assert_eq!(out.layers["WALL"].entity_count, 1);
        assert_eq!(out.view_bounds, Some(scope.bounds));
    }

    #[test]
    fn unclaimed_wall_line_flagged() {
        // 双线墙 y=2000/2240 被候选中心线 y=2120 认领；另一条墙线无人认领
        let doc = doc_with(vec![
            line("WALL", 0.0, 2000.0, 8000.0, 2000.0),
            line("WALL", 0.0, 2240.0, 8000.0, 2240.0),
            line("WALL", 0.0, 6000.0, 8000.0, 6000.0),
            line("AXIS", 0.0, 9000.0, 8000.0, 9000.0),
        ]);
        let mut cand = GeoCandidate {
            kind: GeoKind::Wall,
            width_m: 0.24,
            ..Default::default()
        };
        cand.endpoints = Some(((0.0, 2120.0), (8000.0, 2120.0)));
        let un = unclaimed_wall_primitives(&doc, &[cand]);
        assert_eq!(un, vec![2]);
        // 无候选：全部墙线未认领，轴线不算
        assert_eq!(unclaimed_wall_primitives(&doc, &[]), vec![0, 1, 2]);
    }

    #[test]
    fn source_label_roundtrip_for_persistence() {
        // .gcsp 存中文来源标签：label -> from_label 必须一一对应，
        // 未知/空标签（旧文件或手工改过）退化为框选而不丢分幅
        for src in [
            SheetScopeSource::AutoFrame,
            SheetScopeSource::Cluster,
            SheetScopeSource::Manual,
        ] {
            assert_eq!(SheetScopeSource::from_label(src.label()), src);
        }
        assert_eq!(SheetScopeSource::from_label(""), SheetScopeSource::Manual);
        assert_eq!(
            SheetScopeSource::from_label("未知来源"),
            SheetScopeSource::Manual
        );
        // 分幅本体序列化往返：名称/bounds/楼层/层高/来源完整保留
        let scope = SheetScope {
            name: "分幅1".into(),
            bounds: (500.0, 500.0, 15500.0, 10500.0),
            floor: "1F".into(),
            storey_height_m: Some(3.6),
            floor_count: Some(5),
            source: SheetScopeSource::AutoFrame,
        };
        let txt = serde_json::to_string(&scope).unwrap();
        let back: SheetScope = serde_json::from_str(&txt).unwrap();
        assert_eq!(back, scope);
        assert_eq!(back.floor_count, Some(5));
        // 旧数据无 floor_count 字段：serde 默认 None（按 1 层），不丢分幅
        let old: SheetScope = serde_json::from_str(
            r#"{"name":"旧幅","bounds":[0.0,0.0,1000.0,1000.0],"floor":"2F","storey_height_m":3.0,"source":"Manual"}"#,
        )
        .unwrap();
        assert_eq!(old.floor_count, None);
        // 自动分幅/框选构造默认未指定层数
        assert_eq!(
            SheetScope::manual("x".into(), (0.0, 0.0, 1.0, 1.0)).floor_count,
            None
        );
    }

    fn add_text(doc: &mut CadDocument, x: f64, y: f64, text: &str) {
        doc.text_items.push(crate::CadTextItem {
            layer: "TEXT".into(),
            text: text.into(),
            x,
            y,
            block_instance: None,
        });
    }

    fn scope_of(bounds: (f64, f64, f64, f64)) -> SheetScope {
        SheetScope::manual("测试幅".into(), bounds)
    }

    #[test]
    fn classify_by_sheet_title() {
        let scope = scope_of((0.0, 0.0, 15000.0, 10000.0));
        for title in ["一层平面图", "二层楼层平面", "一 层 平 面 图"] {
            let mut doc = doc_with(vec![]);
            add_text(&mut doc, 1000.0, 1000.0, title);
            let (kind, reason) = classify_sheet_kind(&doc, &scope);
            assert_eq!(kind, SheetKind::Plan, "{title}: {reason}");
        }
        for title in [
            "封面",
            "建筑设计说明",
            "图纸目录",
            "建筑说明",
            "图例",
            "南立面图",
            "1-1剖面图",
            "节点详图",
            "卫生间大样图",
        ] {
            let mut doc = doc_with(vec![]);
            add_text(&mut doc, 1000.0, 1000.0, title);
            let (kind, reason) = classify_sheet_kind(&doc, &scope);
            assert_eq!(kind, SheetKind::Excluded, "{title}: {reason}");
        }
        // 幅外文字不算本幅图名
        let mut doc = doc_with(vec![]);
        add_text(&mut doc, 20000.0, 1000.0, "一层平面图");
        assert_eq!(classify_sheet_kind(&doc, &scope).0, SheetKind::Unknown);
    }

    #[test]
    fn classify_title_precedence_and_references() {
        let scope = scope_of((0.0, 0.0, 15000.0, 10000.0));
        // 平面图带说明注脚+图例框：仍是平面图，不误排
        let mut doc = doc_with(vec![]);
        add_text(&mut doc, 1000.0, 9000.0, "一层平面图");
        add_text(&mut doc, 1000.0, 1000.0, "说明");
        add_text(&mut doc, 12000.0, 1000.0, "图例");
        assert_eq!(classify_sheet_kind(&doc, &scope).0, SheetKind::Plan);
        // 目录幅罗列各层平面图名：决定性排除，不被平面分反判
        let mut doc = doc_with(vec![]);
        add_text(&mut doc, 1000.0, 9000.0, "图纸目录");
        add_text(&mut doc, 1000.0, 8000.0, "一层平面图");
        add_text(&mut doc, 1000.0, 7000.0, "二层平面图");
        let (kind, reason) = classify_sheet_kind(&doc, &scope);
        assert_eq!(kind, SheetKind::Excluded, "{reason}");
        assert!(reason.contains("目录"), "{reason}");
        // 立面图引用平面图位置：引用式提及只记弱分，仍排除
        let mut doc = doc_with(vec![]);
        add_text(&mut doc, 1000.0, 9000.0, "南立面图");
        add_text(&mut doc, 1000.0, 1000.0, "平面位置见一层平面图");
        assert_eq!(classify_sheet_kind(&doc, &scope).0, SheetKind::Excluded);
        // 平面图引用设计说明：不触发决定性排除
        let mut doc = doc_with(vec![]);
        add_text(&mut doc, 1000.0, 9000.0, "一层平面图");
        add_text(&mut doc, 1000.0, 1000.0, "墙体做法详见设计说明");
        assert_eq!(classify_sheet_kind(&doc, &scope).0, SheetKind::Plan);
    }

    #[test]
    fn classify_without_title_by_geometry() {
        let scope = scope_of((0.0, 0.0, 15000.0, 10000.0));
        // 无图名、墙线密集（20 条×12m=240m，为周长 50m 的 4.8 倍）→ 平面
        let prims: Vec<_> = (0..20)
            .map(|k| {
                let y = 1000.0 + k as f64 * 400.0;
                line("WALL", 1000.0, y, 13000.0, y)
            })
            .collect();
        let doc = doc_with(prims);
        let (kind, reason) = classify_sheet_kind(&doc, &scope);
        assert_eq!(kind, SheetKind::Plan, "{reason}");
        assert!(reason.contains("墙线总长240.0m"), "{reason}");
        // 无图名、文字密集墙线少（说明页式）→ 排除
        let mut doc = doc_with(vec![line("WALL", 1000.0, 1000.0, 3000.0, 1000.0)]);
        for k in 0..30 {
            add_text(
                &mut doc,
                1000.0,
                1000.0 + k as f64 * 300.0,
                "本工程墙体采用蒸压加气混凝土砌块强度等级不低于规定要求",
            );
        }
        let (kind, reason) = classify_sheet_kind(&doc, &scope);
        assert_eq!(kind, SheetKind::Excluded, "{reason}");
        // 空幅 / 特征不明显 → 未知，待用户确认
        let doc = doc_with(vec![line("WALL", 1000.0, 1000.0, 9000.0, 1000.0)]);
        assert_eq!(classify_sheet_kind(&doc, &scope).0, SheetKind::Unknown);
    }

    #[test]
    fn detect_frames_names_carry_kind() {
        // 左幅平面图、右幅设计说明：名称带分类后缀，序号按同类计
        let mut doc = doc_with(vec![
            rect("图框", 0.0, 0.0, 16000.0, 11000.0),
            rect("图框", 20000.0, 0.0, 36000.0, 11000.0),
            line("WALL", 2000.0, 2000.0, 10000.0, 2000.0),
        ]);
        add_text(&mut doc, 8000.0, 9000.0, "一层平面图");
        add_text(&mut doc, 28000.0, 9000.0, "设计说明");
        let scopes = detect_sheet_frames(&doc);
        let names: Vec<&str> = scopes.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["平面图幅1", "排除幅1(设计说明)"], "{scopes:?}");
    }

    #[test]
    fn cluster_fallback_two_plans() {
        // 无图框：两簇相距 20m 的线条各自成幅
        let mut prims = Vec::new();
        for k in 0..30 {
            let y = 1000.0 + k as f64 * 200.0;
            prims.push(line("WALL", 1000.0, y, 9000.0, y));
            prims.push(line("WALL", 31000.0, y, 39000.0, y));
        }
        let doc = doc_with(prims);
        let scopes = detect_sheet_frames(&doc);
        assert_eq!(scopes.len(), 2, "{scopes:?}");
        assert_eq!(scopes[0].source, SheetScopeSource::Cluster);
        // 无图名但墙线密集：几何兜底判平面，名称带分类
        assert_eq!(scopes[0].name, "平面图幅1");
        assert_eq!(scopes[1].name, "平面图幅2");
    }

    #[test]
    fn annotation_dayang_does_not_exclude_plan() {
        let scope = scope_of((0.0, 0.0, 15000.0, 10000.0));
        // 真图误排原句：注释含「大样」但不是图名；无平面图名时
        // 靠墙线密集几何判回平面图（降权+几何兜底）
        let prims: Vec<_> = (0..20)
            .map(|k| {
                let y = 1000.0 + k as f64 * 400.0;
                line("WALL", 1000.0, y, 13000.0, y)
            })
            .collect();
        let mut doc = doc_with(prims);
        add_text(
            &mut doc,
            1000.0,
            9500.0,
            "8、楼梯及核心筒与大样有冲突时，以大样为准。",
        );
        let (kind, reason) = classify_sheet_kind(&doc, &scope);
        assert_eq!(kind, SheetKind::Plan, "{reason}");
        assert!(reason.contains("降权"), "{reason}");

        // 图名优先：平面图名 + 大样注释/图例框，仍是平面图
        let mut doc = doc_with(vec![]);
        add_text(&mut doc, 1000.0, 9000.0, "六至十一层平面图");
        add_text(
            &mut doc,
            1000.0,
            1000.0,
            "8、楼梯及核心筒与大样有冲突时，以大样为准。",
        );
        add_text(&mut doc, 12000.0, 1000.0, "节点大样见详图");
        assert_eq!(classify_sheet_kind(&doc, &scope).0, SheetKind::Plan);

        // 真大样图图名仍排除（强图名不被几何翻案）
        let mut doc = doc_with(vec![]);
        add_text(&mut doc, 1000.0, 9000.0, "卫生间大样图");
        assert_eq!(classify_sheet_kind(&doc, &scope).0, SheetKind::Excluded);
        // 注释句提及设计说明不触发决定性排除
        let mut doc = doc_with(vec![]);
        add_text(&mut doc, 1000.0, 9000.0, "一层平面图");
        add_text(
            &mut doc,
            1000.0,
            1000.0,
            "3、与设计说明有冲突时，以设计说明为准。",
        );
        assert_eq!(classify_sheet_kind(&doc, &scope).0, SheetKind::Plan);
        // 只有弱注释、无几何特征：未知待确认，不凭注释排除
        let mut doc = doc_with(vec![]);
        add_text(&mut doc, 1000.0, 1000.0, "节点大样见详图");
        assert_eq!(classify_sheet_kind(&doc, &scope).0, SheetKind::Unknown);
    }
    #[test]
    fn beta34_duplicate_sheet_groups() {
        let info = |index, building: &str, floor: &str, name: &str| SheetDedupInfo {
            index,
            building: building.into(),
            floor: floor.into(),
            name: name.into(),
        };
        // 两栋楼各重复：同楼栋同楼层判重，不同楼栋不判
        let infos = vec![
            info(0, "1-1#", "6-12F", "平面图幅1"),
            info(1, "1-2#", "6-12F", "平面图幅2"),
            info(2, "1-1#", "6-12F", "平面图幅3"),
            info(3, "1-1#", "13F", "平面图幅4"),
        ];
        assert_eq!(duplicate_sheet_groups(&infos), vec![vec![0, 2]]);
        // 同名拷贝（楼层未知）
        let infos = vec![
            info(0, "", "", "六层平面图"),
            info(1, "", "", "六层平面图副本"),
            info(2, "", "", "七层平面图"),
        ];
        assert_eq!(duplicate_sheet_groups(&infos), vec![vec![0, 1]]);
        // 自动泛称名不判同名；同楼层不同图名不判（楼栋未知）
        let infos = vec![
            info(0, "", "6F", "平面图幅1"),
            info(1, "", "6F", "平面图幅2"),
        ];
        assert!(duplicate_sheet_groups(&infos).is_empty());
        // 真图首幅楼层未知：同栋已有两幅同楼层拷贝时参与判重；
        // 同栋已知楼层不唯一则不猜
        let infos = vec![
            info(0, "1-1#", "", "平面图幅1"),
            info(1, "1-2#", "6-18F", "平面图幅2"),
            info(2, "1-1#", "6-11F", "平面图幅3"),
            info(3, "1-1#", "6-11F", "平面图幅5"),
            info(4, "1-2#", "6-18F", "平面图幅4"),
        ];
        assert_eq!(
            duplicate_sheet_groups(&infos),
            vec![vec![0, 2, 3], vec![1, 4]]
        );
        let infos = vec![
            info(0, "1-1#", "", "平面图幅1"),
            info(1, "1-1#", "6F", "平面图幅2"),
            info(2, "1-1#", "7F", "平面图幅3"),
        ];
        assert!(duplicate_sheet_groups(&infos).is_empty());
    }
}

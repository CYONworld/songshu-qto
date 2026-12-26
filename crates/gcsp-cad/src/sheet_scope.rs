//! beta.17 评审步骤7：分幅框选 + 复核着色（未认领墙线标红）。
//!
//! 一个 DWG 常并排放多层平面和详图，全部一起算量会串楼层。本模块：
//! - `detect_sheet_frames`：按图框自动分幅——找大尺寸轴对齐闭合矩形
//!   （图框层优先），双层图框取内框；无图框时退回空间聚类（图元
//!   包围盒扩张后连通域），相距远的平面图各自成幅。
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
use std::collections::{BTreeMap, HashMap, HashSet};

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
/// 持久化：随所属图纸存入 .gcsp（core 的 SheetScopeRecord，app 层转换）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SheetScope {
    pub name: String,
    pub bounds: (f64, f64, f64, f64),
    #[serde(default)]
    pub floor: String,
    #[serde(default)]
    pub storey_height_m: Option<f64>,
    pub source: SheetScopeSource,
}

impl SheetScope {
    pub fn manual(name: String, bounds: (f64, f64, f64, f64)) -> Self {
        Self {
            name,
            bounds: normalize_bounds(bounds),
            floor: String::new(),
            storey_height_m: None,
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
        return name_scopes(kept, SheetScopeSource::AutoFrame);
    }
    // 无图框（或只有一幅）：空间聚类找并排平面
    let clusters = cluster_scopes(doc, scale);
    if clusters.len() >= 2 {
        return name_scopes(clusters, SheetScopeSource::Cluster);
    }
    if kept.len() == 1 {
        return name_scopes(kept, SheetScopeSource::AutoFrame);
    }
    Vec::new()
}

fn name_scopes(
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
    bounds_list
        .into_iter()
        .enumerate()
        .map(|(i, bounds)| SheetScope {
            name: format!("分幅{}", i + 1),
            bounds,
            floor: String::new(),
            storey_height_m: None,
            source,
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
    let mut out = Vec::new();
    for (i, prim) in doc.primitives.iter().enumerate() {
        if classify_layer_category(prim.layer()) != ComponentCategory::Wall {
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
            !walls.iter().any(|&(wa, wb, thick_m)| {
                let tol_raw = ((thick_m * 0.5).max(0.05) + 0.03) / scale;
                point_segment_claim(mid, wa, wb, tol_raw)
            })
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
            source: SheetScopeSource::AutoFrame,
        };
        let txt = serde_json::to_string(&scope).unwrap();
        let back: SheetScope = serde_json::from_str(&txt).unwrap();
        assert_eq!(back, scope);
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
    }
}

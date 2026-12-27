//! 墙中心线网络（评审步骤4/6）：把墙候选的中心线端点连成可计量
//! 的墙段网络——相邻墙端点延伸到交线、共线墙段跨门窗洞口连通、
//! 洞口挂载到所在墙段并扣体积、墙柱重叠扣减、按墙厚分组汇总
//! 中心线长。墙体积口径：`Σ by_thickness(墙厚×中心线长)×层高
//! − opening_deduction_m3 − column_overlap_deduction_m3`。
//!
//! 中心线长口径（避免交点重复计量）：
//! - L 形转角两墙都到中心线交点（外墙中心线周长×墙厚恰为墙环
//!   平面面积，不重不漏）；
//! - T 形交点支墙只算到主墙内边线（净长），如 8×6m 外墙中心线
//!   + 中间内墙：总长 = 2×(8+6) + (6−0.24) = 33.76m；
//! - 十字交点一方向贯通、另一方向在贯通墙两侧按净长分段；
//! - 门窗洞口段中心线长照算（毛长），洞口体积单独扣减。
//!
//! 坐标约定（与 `GeoCandidate` 一致）：`WallSegment.a/b` 与
//! `WallOpening.center` 为图纸原始坐标（画布定位用）；
//! `length_m/thickness_m/width_m/height_m` 与扣减量为米制。

use crate::CadDocument;
use crate::geometry::{GeoCandidate, GeoKind, doc_scale, snap_wall_thickness_m};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub(crate) type Pt = (f64, f64);

pub(crate) fn sub(a: Pt, b: Pt) -> Pt {
    (a.0 - b.0, a.1 - b.1)
}
pub(crate) fn add(a: Pt, b: Pt) -> Pt {
    (a.0 + b.0, a.1 + b.1)
}
pub(crate) fn mul(a: Pt, k: f64) -> Pt {
    (a.0 * k, a.1 * k)
}
pub(crate) fn dot(a: Pt, b: Pt) -> f64 {
    a.0 * b.0 + a.1 * b.1
}
pub(crate) fn cross(a: Pt, b: Pt) -> f64 {
    a.0 * b.1 - a.1 * b.0
}
pub(crate) fn dist(a: Pt, b: Pt) -> f64 {
    let d = sub(a, b);
    dot(d, d).sqrt()
}
pub(crate) fn unit(a: Pt) -> Pt {
    let l = dot(a, a).sqrt();
    if l < 1e-12 {
        (0.0, 0.0)
    } else {
        (a.0 / l, a.1 / l)
    }
}

/// 点到线段的距离与最近点。
pub(crate) fn point_segment_closest(p: Pt, a: Pt, b: Pt) -> (f64, Pt) {
    let ab = sub(b, a);
    let len2 = dot(ab, ab);
    if len2 < 1e-12 {
        return (dist(p, a), a);
    }
    let t = (dot(sub(p, a), ab) / len2).clamp(0.0, 1.0);
    let q = add(a, mul(ab, t));
    (dist(p, q), q)
}

/// 一条墙中心线段（内部米制）。`room_face` 复用同一套
/// 延伸/共线桥接逻辑建房间围合图。
#[derive(Debug, Clone)]
pub(crate) struct CenterSeg {
    pub a: Pt,
    pub b: Pt,
    pub thickness_m: f64,
    pub layer: String,
}

impl CenterSeg {
    pub fn len(&self) -> f64 {
        dist(self.a, self.b)
    }
    pub fn dir(&self) -> Pt {
        unit(sub(self.b, self.a))
    }
    pub fn mid(&self) -> Pt {
        mul(add(self.a, self.b), 0.5)
    }
}

/// 从墙候选提取中心线段（米制）。有 `endpoints` 者直接用；
/// 无 endpoints 者：`derive_from_bounds=true`（房间围合）时按
/// bounds 长轴 + center + length_m 推导轴向中心线（斜墙 bounds
/// 短边远大于墙厚时不推导）；否则（墙网络）放入 fallback 清单，
/// 由调用方按 length_m 计入按墙厚汇总、不进网络。
pub(crate) fn wall_center_segments<'a>(
    walls: &'a [GeoCandidate],
    scale: f64,
    derive_from_bounds: bool,
) -> (Vec<CenterSeg>, Vec<&'a GeoCandidate>) {
    let mut segs = Vec::new();
    let mut fallback = Vec::new();
    for w in walls.iter().filter(|c| c.kind == GeoKind::Wall) {
        let thickness_m = snap_wall_thickness_m(w.width_m);
        let seg = match w.endpoints {
            Some((a, b)) => {
                let (a, b) = ((a.0 * scale, a.1 * scale), (b.0 * scale, b.1 * scale));
                if dist(a, b) >= 0.05 && a.0.is_finite() && b.0.is_finite() {
                    Some(CenterSeg {
                        a,
                        b,
                        thickness_m,
                        layer: w.layer.clone(),
                    })
                } else {
                    None
                }
            }
            None if derive_from_bounds => {
                let bw = (w.bounds.2 - w.bounds.0).abs() * scale;
                let bh = (w.bounds.3 - w.bounds.1).abs() * scale;
                let (long_b, short_b) = (bw.max(bh), bw.min(bh));
                if w.length_m.is_finite()
                    && w.length_m >= 0.05
                    && short_b <= w.width_m.max(0.05) + 0.15
                    && long_b >= 0.8 * w.length_m
                {
                    let center = (w.center.0 * scale, w.center.1 * scale);
                    let dir = if bw >= bh { (1.0, 0.0) } else { (0.0, 1.0) };
                    Some(CenterSeg {
                        a: sub(center, mul(dir, w.length_m / 2.0)),
                        b: add(center, mul(dir, w.length_m / 2.0)),
                        thickness_m,
                        layer: w.layer.clone(),
                    })
                } else {
                    None
                }
            }
            None => None,
        };
        match seg {
            Some(s) => segs.push(s),
            None => fallback.push(w),
        }
    }
    (segs, fallback)
}

/// 共线墙段合并/桥接：方向平行、横向偏移 ≤ 半墙厚（下限 60mm）、
/// 墙厚接近、纵向间隙满足 `bridge(gap_m, gap_midpoint, dir)` 时
/// 并为一段（取并集跨度，横向位置/墙厚按长度加权，图层取长段）。
/// 重叠段 gap 为负。反复合并至不动点。
pub(crate) fn merge_collinear_segments(
    mut segs: Vec<CenterSeg>,
    bridge: &dyn Fn(f64, Pt, Pt) -> bool,
) -> Vec<CenterSeg> {
    loop {
        let mut merged_any = false;
        'outer: for i in 0..segs.len() {
            for j in (i + 1)..segs.len() {
                let (si, sj) = (&segs[i], &segs[j]);
                // beta.26 距离预过滤：桥接间隙上限约 3m，中点距
                // 超过半长和+4m 不可能合并（多幅并排时省掉绝大
                // 多数逐对判定，旧版重启式扫描真图房间求面 2.5s）
                let (mi, mj) = (si.mid(), sj.mid());
                let max_mid = (si.len() + sj.len()) * 0.5 + 4.0;
                if (mi.0 - mj.0).abs() > max_mid || (mi.1 - mj.1).abs() > max_mid {
                    continue;
                }
                let (di, dj) = (si.dir(), sj.dir());
                if cross(di, dj).abs() > 0.035 {
                    continue; // 不平行
                }
                let min_t = si.thickness_m.min(sj.thickness_m);
                if (si.thickness_m - sj.thickness_m).abs() > 0.08_f64.max(0.4 * min_t) {
                    continue;
                }
                // 以长段为基准线
                let (base, other) = if si.len() >= sj.len() {
                    (si, sj)
                } else {
                    (sj, si)
                };
                let dir = base.dir();
                let normal = (-dir.1, dir.0);
                let lateral = dot(sub(other.mid(), base.mid()), normal).abs();
                if lateral > (0.5 * min_t).max(0.06) {
                    continue; // 平行双墙，不合并
                }
                let interval = |s: &CenterSeg| {
                    let (ta, tb) = (dot(s.a, dir), dot(s.b, dir));
                    (ta.min(tb), ta.max(tb))
                };
                let (ia, ib) = (interval(si), interval(sj));
                let gap = ia.0.max(ib.0) - ia.1.min(ib.1);
                let c_base = dot(base.mid(), normal);
                let gap_mid_t = (ia.1.min(ib.1) + ia.0.max(ib.0)) / 2.0;
                let gap_mid = add(mul(dir, gap_mid_t), mul(normal, c_base));
                if !bridge(gap, gap_mid, dir) {
                    continue;
                }
                let (li, lj) = (si.len(), sj.len());
                let total = (li + lj).max(1e-9);
                let c = (dot(si.mid(), normal) * li + dot(sj.mid(), normal) * lj) / total;
                let t0 = ia.0.min(ib.0);
                let t1 = ia.1.max(ib.1);
                let merged = CenterSeg {
                    a: add(mul(dir, t0), mul(normal, c)),
                    b: add(mul(dir, t1), mul(normal, c)),
                    thickness_m: snap_wall_thickness_m(
                        (si.thickness_m * li + sj.thickness_m * lj) / total,
                    ),
                    layer: base.layer.clone(),
                };
                segs[i] = merged;
                segs.remove(j);
                merged_any = true;
                break 'outer;
            }
        }
        if !merged_any {
            return segs;
        }
    }
}

/// 中心线交点延伸：墙端点距相邻墙中心线交线 ≤0.5m 时，把端点
/// 延伸到两中心线交点（内墙端在外墙内边线、转角两墙各差半墙厚
/// 等情形）。只延伸、不缩短；平行墙不延伸（共线桥接另行处理）。
/// 两轮迭代吸收链式延伸。
pub(crate) fn extend_segments_to_intersections(segs: &mut [CenterSeg]) {
    const MAX_EXTEND_M: f64 = 0.5;
    for _ in 0..2 {
        for i in 0..segs.len() {
            for end in 0..2 {
                let (endpoint, other_end) = if end == 0 {
                    (segs[i].a, segs[i].b)
                } else {
                    (segs[i].b, segs[i].a)
                };
                let outward = unit(sub(endpoint, other_end));
                if outward == (0.0, 0.0) {
                    continue;
                }
                let mut best: Option<(f64, Pt)> = None;
                for (j, sj) in segs.iter().enumerate() {
                    if j == i {
                        continue;
                    }
                    // beta.26 包围盒预过滤：交点在端点 0.5m 内且
                    // 落在对方段 ±0.5m，对方包围盒外扩 1m 不含
                    // 端点则不可能
                    if endpoint.0 < sj.a.0.min(sj.b.0) - 1.0
                        || endpoint.0 > sj.a.0.max(sj.b.0) + 1.0
                        || endpoint.1 < sj.a.1.min(sj.b.1) - 1.0
                        || endpoint.1 > sj.a.1.max(sj.b.1) + 1.0
                    {
                        continue;
                    }
                    let dj = sj.dir();
                    let denom = cross(outward, dj);
                    if denom.abs() < 0.25 {
                        continue; // 近平行（夹角 <约 15°）
                    }
                    // 交点 p = endpoint + outward*t = sj.a + dj*s
                    let rel = sub(sj.a, endpoint);
                    let t = cross(rel, dj) / cross(outward, dj);
                    let s = cross(rel, outward) / cross(outward, dj);
                    if !(0.001..=MAX_EXTEND_M).contains(&t) {
                        continue;
                    }
                    // 交点须落在对方墙段上（允许对方也差 ≤0.5m 到交点，
                    // 如转角两墙各短半墙厚）
                    if s < -MAX_EXTEND_M || s > sj.len() + MAX_EXTEND_M {
                        continue;
                    }
                    if best.map(|(bt, _)| t < bt).unwrap_or(true) {
                        best = Some((t, add(endpoint, mul(outward, t))));
                    }
                }
                if let Some((_, p)) = best {
                    if end == 0 {
                        segs[i].a = p;
                    } else {
                        segs[i].b = p;
                    }
                }
            }
        }
    }
}

/// 十字交点处理：两墙中心线在内部相交时，厚/长者贯通，另一墙
/// 在贯通墙两侧分段并止于其边线（净长），避免交点方块重复计量。
fn split_crossings(segs: &mut Vec<CenterSeg>) {
    for _ in 0..64 {
        let mut action: Option<(usize, Vec<CenterSeg>)> = None;
        'search: for i in 0..segs.len() {
            for j in (i + 1)..segs.len() {
                let (si, sj) = (&segs[i], &segs[j]);
                // beta.26 距离预过滤：桥接间隙上限约 3m，中点距
                // 超过半长和+4m 不可能合并（多幅并排时省掉绝大
                // 多数逐对判定，旧版重启式扫描真图房间求面 2.5s）
                let (mi, mj) = (si.mid(), sj.mid());
                let max_mid = (si.len() + sj.len()) * 0.5 + 4.0;
                if (mi.0 - mj.0).abs() > max_mid || (mi.1 - mj.1).abs() > max_mid {
                    continue;
                }
                let (di, dj) = (si.dir(), sj.dir());
                let denom = cross(di, dj);
                if denom.abs() < 0.25 {
                    continue;
                }
                let rel = sub(sj.a, si.a);
                let ti = cross(rel, dj) / cross(di, dj);
                let tj = cross(rel, di) / cross(di, dj);
                let margin = 0.5 * si.thickness_m.max(sj.thickness_m) + 0.02;
                if ti <= margin
                    || ti >= si.len() - margin
                    || tj <= margin
                    || tj >= sj.len() - margin
                {
                    continue; // 端部相交（L/T 形）不在此处理
                }
                let p = add(si.a, mul(di, ti));
                // 贯通者：墙厚大者优先，其次长者
                let i_through = si.thickness_m > sj.thickness_m + 1e-9
                    || ((si.thickness_m - sj.thickness_m).abs() <= 1e-9 && si.len() >= sj.len());
                let (split_idx, through_t) = if i_through {
                    (j, si.thickness_m)
                } else {
                    (i, sj.thickness_m)
                };
                let s = &segs[split_idx];
                let d = s.dir();
                // 沿被分段墙方向到贯通墙边线的距离
                let half = (through_t / 2.0) / denom.abs();
                let mut pieces = Vec::new();
                let p1 = sub(p, mul(d, half));
                let p2 = add(p, mul(d, half));
                if dist(s.a, p1) > 0.05 {
                    pieces.push(CenterSeg {
                        a: s.a,
                        b: p1,
                        thickness_m: s.thickness_m,
                        layer: s.layer.clone(),
                    });
                }
                if dist(p2, s.b) > 0.05 {
                    pieces.push(CenterSeg {
                        a: p2,
                        b: s.b,
                        thickness_m: s.thickness_m,
                        layer: s.layer.clone(),
                    });
                }
                if !pieces.is_empty() {
                    action = Some((split_idx, pieces));
                    break 'search;
                }
            }
        }
        match action {
            Some((idx, pieces)) => {
                segs.remove(idx);
                segs.extend(pieces);
            }
            None => return,
        }
    }
}

/// T 形交点净长调整：支墙端点落在主墙中心线附近（延伸后在交线
/// 上、或原图止于内边线、或伸入主墙内）时，把端点移到主墙内边线
/// 上——支墙中心线长只算净长，交点处不与主墙重复计量。
/// 转角（端点近主墙端点）不调整，两墙都到交点。
fn trim_t_junctions(segs: &mut [CenterSeg]) {
    for i in 0..segs.len() {
        for end in 0..2 {
            let (endpoint, other_end) = if end == 0 {
                (segs[i].a, segs[i].b)
            } else {
                (segs[i].b, segs[i].a)
            };
            let branch_dir = unit(sub(endpoint, other_end));
            if branch_dir == (0.0, 0.0) {
                continue;
            }
            let mut best: Option<(f64, Pt)> = None;
            for (j, sj) in segs.iter().enumerate() {
                if j == i {
                    continue;
                }
                let dj = sj.dir();
                if cross(branch_dir, dj).abs() < 0.5 {
                    continue; // 夹角 <30° 不算 T 形交点
                }
                // 端点投影须在主墙内部（近端点为转角，不调整）
                let proj_t = dot(sub(endpoint, sj.a), dj);
                if proj_t <= 0.05 || proj_t >= sj.len() - 0.05 {
                    continue;
                }
                let (d_seg, _) = point_segment_closest(endpoint, sj.a, sj.b);
                if d_seg > 0.55 {
                    continue;
                }
                // 主墙边线：法向偏移 ±半墙厚，取支墙主体所在侧
                let normal = (-dj.1, dj.0);
                let side = dot(sub(other_end, sj.a), normal);
                if side.abs() <= sj.thickness_m / 2.0 {
                    continue; // 支墙主体也在主墙范围内，不调整
                }
                let desired = side.signum() * sj.thickness_m / 2.0;
                let cur = dot(sub(endpoint, sj.a), normal);
                let denom = dot(branch_dir, normal);
                if denom.abs() < 1e-9 {
                    continue;
                }
                // 沿支墙方向移动到边线
                let step = (desired - cur) / denom;
                if step.abs() > 0.55 {
                    continue;
                }
                let p = add(endpoint, mul(branch_dir, step));
                if dist(p, other_end) <= 0.1 {
                    continue;
                }
                if best.map(|(bs, _)| step.abs() < bs).unwrap_or(true) {
                    best = Some((step.abs(), p));
                }
            }
            if let Some((_, p)) = best {
                if end == 0 {
                    segs[i].a = p;
                } else {
                    segs[i].b = p;
                }
            }
        }
    }
}

/// 挂载到墙段上的一个门窗洞口。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WallOpening {
    /// "门" 或 "窗"
    pub kind_label: String,
    /// 洞口宽（米）：规格宽优先，否则候选 length_m
    pub width_m: f64,
    /// 洞口高（米）：规格高优先，否则默认门 2.1m / 窗 1.5m
    pub height_m: f64,
    /// 规格编号（如 "M0921"），无编号为 None
    pub spec_code: Option<String>,
    /// 洞口定位点（图纸原始坐标，候选 center：门为铰点、窗为窗中心）
    pub center: (f64, f64),
    /// 挂载墙厚（m，beta.27）：挂载到的墙段厚度，洞口面积按此
    /// 归组扣减；未挂载为 None（不扣墙体积/抹灰）
    #[serde(default)]
    pub wall_thickness_m: Option<f64>,
    /// 来源候选在 `build_wall_network` 的 `openings` 入参中的下标
    /// （beta.27）：app 据此把挂载墙厚/未挂载状态精确回填到对应
    /// 门窗输入，不靠中心点/编号猜测配对。旧数据为 None。
    #[serde(default)]
    pub source_index: Option<usize>,
}

/// 墙网络中的一段墙（中心线 a→b，图纸原始坐标）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WallSegment {
    pub a: (f64, f64),
    pub b: (f64, f64),
    /// 中心线长（米，毛长含洞口段；T 形交点已按净长调整）
    pub length_m: f64,
    /// 墙厚（米，已归整到常用墙厚/厘米）
    pub thickness_m: f64,
    pub layer: String,
    /// 挂载到本段的门窗洞口
    pub openings: Vec<WallOpening>,
}

/// 墙中心线网络汇总。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WallNetwork {
    pub segments: Vec<WallSegment>,
    /// 中心线总长（米）：网络墙段长 + 无 endpoints 墙候选的
    /// length_m（后者不进网络但计入总长与 by_thickness）
    pub total_centerline_m: f64,
    /// 按墙厚分组的中心线长：(墙厚 m 归整值, 中心线长 m)，按墙厚升序；
    /// 各组长之和 = total_centerline_m
    pub by_thickness: Vec<(f64, f64)>,
    /// 洞口扣减体积（m³）= Σ 洞宽×洞高×所在墙厚；
    /// 洞高取规格高，无规格时门默认 2.1m、窗默认 1.5m。
    /// 未挂载到任何墙段（距墙 >0.6m）的洞口不扣减。
    pub opening_deduction_m3: f64,
    /// 墙柱重叠扣减体积（m³）≈ Σ 柱 bounds 与墙中心线相交长
    /// ×墙厚×层高，封顶不超过墙毛体积。层高无效（≤0）时为 0。
    pub column_overlap_deduction_m3: f64,
    /// 未挂载到任何墙段的门窗洞口（beta.27，距墙 ≥0.6m 或洞宽
    /// 无效）：不扣墙体积/抹灰，app 标 `unmounted` 后仍按樘计数
    /// 并警告复核。旧数据默认空。
    #[serde(default)]
    pub unmounted_openings: Vec<WallOpening>,
    /// 已挂载洞口面积按挂载墙厚分组（beta.27）：(墙厚 m, 洞口
    /// 面积 m²)，按墙厚升序；抹灰按组扣面积、体积扣减 =
    /// Σ 面积×墙厚 = `opening_deduction_m3`。旧数据默认空。
    #[serde(default)]
    pub mounted_opening_area_by_thickness: Vec<(f64, f64)>,
}

/// 洞口候选的参考点（米制）：center 与 endpoints 中点，
/// 挂载/跨洞连通时取距墙最近者（门 center 为铰点、在墙线上；
/// 图块门窗 center 为插入点，可能偏离墙线）。
fn opening_ref_points(c: &GeoCandidate, scale: f64) -> Vec<Pt> {
    let mut pts = vec![(c.center.0 * scale, c.center.1 * scale)];
    if let Some((a, b)) = c.endpoints {
        pts.push(((a.0 + b.0) / 2.0 * scale, (a.1 + b.1) / 2.0 * scale));
    }
    pts
}

fn opening_width_m(c: &GeoCandidate) -> f64 {
    match c.spec_width_mm {
        Some(w) if w.is_finite() && w > 0.0 => w / 1000.0,
        _ => c.length_m,
    }
}

fn opening_height_m(c: &GeoCandidate) -> f64 {
    // 洞高口径：规格高优先；无规格默认门 2.1m、窗 1.5m
    match c.spec_height_mm {
        Some(h) if h.is_finite() && h > 0.0 => h / 1000.0,
        _ if c.kind == GeoKind::Door => 2.1,
        _ => 1.5,
    }
}

/// 构建墙中心线网络。
///
/// - `walls/openings/columns` 为已按类别拆分的候选（函数内仍按
///   kind 过滤，混传无妨）；
/// - 共线墙段间隙 <0.3m 直接连通；间隙更大时若有门窗洞口落在
///   间隙内（洞口参考点在间隙纵向范围内、距墙线 <0.6m，且间隙
///   不超过洞宽+0.6m）则跨洞连通为一段，洞口挂到该段；
/// - 洞口按最近墙段挂载（距离 <0.6m 才挂载并扣体积）；
/// - 无 `endpoints` 的墙候选不进网络（无中心线位置），但其
///   `length_m` 计入 `total_centerline_m` 与 `by_thickness`。
pub fn build_wall_network(
    doc: &CadDocument,
    walls: &[GeoCandidate],
    openings: &[GeoCandidate],
    columns: &[GeoCandidate],
    storey_height_m: f64,
) -> WallNetwork {
    let scale = doc_scale(doc);
    let opening_cands: Vec<(usize, &GeoCandidate)> = openings
        .iter()
        .enumerate()
        .filter(|(_, c)| matches!(c.kind, GeoKind::Door | GeoKind::Window))
        .collect();

    let (segs, fallback) = wall_center_segments(walls, scale, false);
    // 跨洞连通判定：间隙内有门窗洞口
    let bridge = |gap: f64, gap_mid: Pt, dir: Pt| -> bool {
        if gap < 0.3 {
            return true; // 小间隙/重叠：同一面墙被打断
        }
        if gap > 4.0 {
            return false;
        }
        let normal = (-dir.1, dir.0);
        opening_cands.iter().any(|(_, c)| {
            let width = opening_width_m(c);
            if !width.is_finite() || gap > width + 0.6 {
                return false;
            }
            opening_ref_points(c, scale).iter().any(|&p| {
                let rel = sub(p, gap_mid);
                dot(rel, dir).abs() <= gap / 2.0 + 0.2 && dot(rel, normal).abs() < 0.6
            })
        })
    };
    let segs = merge_collinear_segments(segs, &bridge);
    let mut segs = segs;
    extend_segments_to_intersections(&mut segs);
    // 延伸后可能新产生小间隙/重叠，再合并一轮
    let mut segs = merge_collinear_segments(segs, &bridge);
    split_crossings(&mut segs);
    trim_t_junctions(&mut segs);
    segs.retain(|s| s.len() > 0.05);

    // 洞口挂载到最近墙段（距离 <0.6m）；未挂载单列返回，
    // 不扣墙体积/抹灰（beta.27，app 据此标 unmounted 并警告）
    let mut seg_openings: Vec<Vec<WallOpening>> = vec![Vec::new(); segs.len()];
    let mut unmounted_openings: Vec<WallOpening> = Vec::new();
    let mut mounted_area_groups: BTreeMap<i64, (f64, f64)> = BTreeMap::new();
    let mut opening_deduction_m3 = 0.0;
    for &(source_index, c) in &opening_cands {
        let width_m = opening_width_m(c);
        let height_m = opening_height_m(c);
        let mut opening = WallOpening {
            kind_label: c.kind.label().to_string(),
            width_m: if width_m.is_finite() && width_m > 0.0 {
                width_m
            } else {
                0.0
            },
            height_m,
            spec_code: c.spec_code.clone(),
            center: c.center,
            wall_thickness_m: None,
            source_index: Some(source_index),
        };
        if !width_m.is_finite() || width_m <= 0.0 {
            unmounted_openings.push(opening);
            continue;
        }
        let refs = opening_ref_points(c, scale);
        let mut best: Option<(f64, usize)> = None;
        for (i, s) in segs.iter().enumerate() {
            let d = refs
                .iter()
                .map(|&p| point_segment_closest(p, s.a, s.b).0)
                .fold(f64::INFINITY, f64::min);
            if best.map(|(bd, _)| d < bd).unwrap_or(true) {
                best = Some((d, i));
            }
        }
        let mounted_seg = best.and_then(|(d, i)| (d < 0.6).then_some(i));
        let Some(i) = mounted_seg else {
            // 距墙太远/无墙段：不挂载、不扣减（仍可按樘计数）
            unmounted_openings.push(opening);
            continue;
        };
        let thickness_m = segs[i].thickness_m;
        opening_deduction_m3 += width_m * height_m * thickness_m;
        opening.wall_thickness_m = Some(thickness_m);
        let group = mounted_area_groups
            .entry((thickness_m * 1000.0).round() as i64)
            .or_insert((thickness_m, 0.0));
        group.1 += width_m * height_m;
        seg_openings[i].push(opening);
    }

    // 按墙厚分组（网络段 + 无 endpoints 的 fallback 墙）
    let mut groups: BTreeMap<i64, (f64, f64)> = BTreeMap::new();
    let mut add_group = |thickness_m: f64, length_m: f64| {
        if length_m.is_finite() && length_m > 0.0 {
            let t = snap_wall_thickness_m(thickness_m);
            let e = groups
                .entry((t * 1000.0).round() as i64)
                .or_insert((t, 0.0));
            e.1 += length_m;
        }
    };
    for s in &segs {
        add_group(s.thickness_m, s.len());
    }
    for w in &fallback {
        add_group(w.width_m, w.length_m);
    }
    let by_thickness: Vec<(f64, f64)> = groups.into_values().collect();
    let total_centerline_m: f64 = by_thickness.iter().map(|(_, l)| l).sum();

    // 墙柱重叠扣减：柱 bounds（米制矩形）与墙中心线相交长
    // ×墙厚×层高近似（柱截面压墙部分不重复计量），封顶墙毛体积
    let height = if storey_height_m.is_finite() && storey_height_m > 0.0 {
        storey_height_m
    } else {
        0.0
    };
    let gross_volume_m3: f64 = by_thickness.iter().map(|(t, l)| t * l * height).sum();
    let mut column_overlap_deduction_m3 = 0.0;
    if height > 0.0 {
        for col in columns.iter().filter(|c| c.kind == GeoKind::Column) {
            let rect = (
                col.bounds.0.min(col.bounds.2) * scale,
                col.bounds.1.min(col.bounds.3) * scale,
                col.bounds.0.max(col.bounds.2) * scale,
                col.bounds.1.max(col.bounds.3) * scale,
            );
            if rect.2 - rect.0 < 1e-9 || rect.3 - rect.1 < 1e-9 {
                continue;
            }
            for s in &segs {
                let inside = segment_rect_inside_length(s.a, s.b, rect);
                column_overlap_deduction_m3 += inside * s.thickness_m * height;
            }
        }
        column_overlap_deduction_m3 = column_overlap_deduction_m3.min(gross_volume_m3);
    }

    let mut segments: Vec<WallSegment> = segs
        .into_iter()
        .zip(seg_openings)
        .map(|(s, openings)| WallSegment {
            a: (s.a.0 / scale, s.a.1 / scale),
            b: (s.b.0 / scale, s.b.1 / scale),
            length_m: s.len(),
            thickness_m: s.thickness_m,
            layer: s.layer,
            openings,
        })
        .collect();
    segments.sort_by(|x, y| {
        x.a.0
            .partial_cmp(&y.a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(
                x.a.1
                    .partial_cmp(&y.a.1)
                    .unwrap_or(std::cmp::Ordering::Equal),
            )
            .then(
                x.b.0
                    .partial_cmp(&y.b.0)
                    .unwrap_or(std::cmp::Ordering::Equal),
            )
            .then(
                x.b.1
                    .partial_cmp(&y.b.1)
                    .unwrap_or(std::cmp::Ordering::Equal),
            )
    });

    WallNetwork {
        segments,
        total_centerline_m,
        by_thickness,
        opening_deduction_m3,
        column_overlap_deduction_m3,
        unmounted_openings,
        mounted_opening_area_by_thickness: mounted_area_groups.into_values().collect(),
    }
}

/// 线段落在轴对齐矩形内的长度（Liang–Barsky 裁剪）。
fn segment_rect_inside_length(a: Pt, b: Pt, rect: (f64, f64, f64, f64)) -> f64 {
    let d = sub(b, a);
    let (mut t0, mut t1) = (0.0_f64, 1.0_f64);
    for (p, q) in [
        (-d.0, a.0 - rect.0),
        (d.0, rect.2 - a.0),
        (-d.1, a.1 - rect.1),
        (d.1, rect.3 - a.1),
    ] {
        if p.abs() < 1e-12 {
            if q < 0.0 {
                return 0.0;
            }
        } else {
            let r = q / p;
            if p < 0.0 {
                t0 = t0.max(r);
            } else {
                t1 = t1.min(r);
            }
            if t0 > t1 {
                return 0.0;
            }
        }
    }
    (t1 - t0).max(0.0) * dist(a, b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ImportDiagnostics, LayerStat};
    use std::collections::BTreeMap;

    pub(crate) fn make_doc(scale: f64) -> CadDocument {
        CadDocument {
            display_name: "synthetic".into(),
            source_sha256: "test".into(),
            primitives: Vec::new(),
            layers: BTreeMap::<String, LayerStat>::new(),
            bounds: (0.0, 0.0, 10000.0, 10000.0),
            view_bounds: None,
            raw_entity_count: 0,
            diagnostics: ImportDiagnostics::default(),
            note: String::new(),
            scale,
            unit_source: Default::default(),
            unit_label: "mm".into(),
            insunits_code: None,
            block_instances: Vec::new(),
            text_items: Vec::new(),
            underlay: None,
        }
    }

    /// 墙候选（mm 原始坐标端点，厚 240mm）
    fn wall(a: Pt, b: Pt) -> GeoCandidate {
        let length_m = dist(a, b) / 1000.0;
        GeoCandidate {
            kind: GeoKind::Wall,
            confidence: 0.9,
            center: ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0),
            bounds: (a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1)),
            length_m,
            area_m2: length_m * 0.24,
            width_m: 0.24,
            label: "墙".into(),
            layer: "墙体".into(),
            endpoints: Some((a, b)),
            ..Default::default()
        }
    }

    fn opening(
        kind: GeoKind,
        center: Pt,
        width_m: f64,
        spec: Option<(&str, f64, f64)>,
    ) -> GeoCandidate {
        GeoCandidate {
            kind,
            confidence: 0.9,
            center,
            bounds: (center.0, center.1, center.0, center.1),
            length_m: width_m,
            label: kind.label().into(),
            layer: "门窗".into(),
            spec_code: spec.map(|(c, _, _)| c.to_string()),
            spec_width_mm: spec.map(|(_, w, _)| w),
            spec_height_mm: spec.map(|(_, _, h)| h),
            ..Default::default()
        }
    }

    #[test]
    fn t_junction_net_length_and_extension() {
        // 外墙中心线 8×6 + 内墙（端点止于外墙内边线 y=120/5880）：
        // 延伸到交线后 T 形按净长，总长 28 + 5.76 = 33.76
        let doc = make_doc(0.001);
        let walls = vec![
            wall((0.0, 0.0), (8000.0, 0.0)),
            wall((0.0, 6000.0), (8000.0, 6000.0)),
            wall((0.0, 0.0), (0.0, 6000.0)),
            wall((8000.0, 0.0), (8000.0, 6000.0)),
            wall((4000.0, 120.0), (4000.0, 5880.0)),
        ];
        let net = build_wall_network(&doc, &walls, &[], &[], 3.0);
        assert_eq!(net.segments.len(), 5, "{net:?}");
        assert!(
            (net.total_centerline_m - 33.76).abs() < 1e-6,
            "{}",
            net.total_centerline_m
        );
        assert_eq!(net.by_thickness.len(), 1);
        assert!((net.by_thickness[0].0 - 0.24).abs() < 1e-9);
        assert!((net.by_thickness[0].1 - 33.76).abs() < 1e-6);
    }

    #[test]
    fn gap_across_opening_connects_and_deducts() {
        // 内墙被 900 门洞打断为两段、南墙被 1500 窗洞打断：
        // 跨洞连通为整段，洞口挂载扣减 (0.9×2.1+1.5×1.5)×0.24
        let doc = make_doc(0.001);
        let walls = vec![
            wall((0.0, 0.0), (1000.0, 0.0)),
            wall((2500.0, 0.0), (8000.0, 0.0)),
            wall((0.0, 6000.0), (8000.0, 6000.0)),
            wall((0.0, 0.0), (0.0, 6000.0)),
            wall((8000.0, 0.0), (8000.0, 6000.0)),
            wall((4000.0, 120.0), (4000.0, 2550.0)),
            wall((4000.0, 3450.0), (4000.0, 5880.0)),
        ];
        let openings = vec![
            opening(
                GeoKind::Door,
                (4000.0, 2550.0),
                0.9,
                Some(("M0921", 900.0, 2100.0)),
            ),
            opening(
                GeoKind::Window,
                (1750.0, 0.0),
                1.5,
                Some(("C1515", 1500.0, 1500.0)),
            ),
        ];
        let net = build_wall_network(&doc, &walls, &openings, &[], 3.0);
        assert_eq!(net.segments.len(), 5, "{net:?}");
        assert!(
            (net.total_centerline_m - 33.76).abs() < 1e-6,
            "{}",
            net.total_centerline_m
        );
        let expect = (0.9 * 2.1 + 1.5 * 1.5) * 0.24;
        assert!(
            (net.opening_deduction_m3 - expect).abs() < 1e-9,
            "{} vs {expect}",
            net.opening_deduction_m3
        );
        // 洞口挂到对应墙段且带规格
        let mounted: Vec<&WallOpening> = net
            .segments
            .iter()
            .flat_map(|s| s.openings.iter())
            .collect();
        assert_eq!(mounted.len(), 2);
        assert!(
            mounted
                .iter()
                .any(|o| o.spec_code.as_deref() == Some("M0921"))
        );
        assert!(
            mounted
                .iter()
                .any(|o| o.spec_code.as_deref() == Some("C1515"))
        );
        // 无洞口的共线大间隙不连通（间隙 1.5m 无窗时保持两段）
        let net2 = build_wall_network(&doc, &walls, &openings[..1], &[], 3.0);
        assert_eq!(net2.segments.len(), 6, "{net2:?}");
        // 小间隙 <0.3m 无洞口也连通
        let walls_small_gap = vec![
            wall((0.0, 0.0), (3000.0, 0.0)),
            wall((3200.0, 0.0), (6000.0, 0.0)),
        ];
        let net3 = build_wall_network(&doc, &walls_small_gap, &[], &[], 3.0);
        assert_eq!(net3.segments.len(), 1);
        assert!((net3.total_centerline_m - 6.0).abs() < 1e-6);
    }

    #[test]
    fn default_opening_heights_and_unmounted() {
        // 无规格：门高默认 2.1、窗高默认 1.5；距墙 >0.6m 的洞口不扣
        let doc = make_doc(0.001);
        let walls = vec![wall((0.0, 0.0), (8000.0, 0.0))];
        let openings = vec![
            opening(GeoKind::Door, (2000.0, 0.0), 0.9, None),
            opening(GeoKind::Window, (5000.0, 0.0), 1.5, None),
            opening(GeoKind::Door, (2000.0, 3000.0), 0.9, None),
        ];
        let net = build_wall_network(&doc, &walls, &openings, &[], 3.0);
        let expect = (0.9 * 2.1 + 1.5 * 1.5) * 0.24;
        assert!((net.opening_deduction_m3 - expect).abs() < 1e-9);
        assert_eq!(net.segments[0].openings.len(), 2);
    }

    #[test]
    fn column_overlap_and_no_endpoints_fallback() {
        let doc = make_doc(0.001);
        let mut no_ep = wall((0.0, 3000.0), (2000.0, 3000.0));
        no_ep.endpoints = None;
        no_ep.width_m = 0.12;
        let walls = vec![wall((0.0, 0.0), (8000.0, 0.0)), no_ep];
        // 400×400 柱压在墙中心线上：相交长 0.4m
        let col = GeoCandidate {
            kind: GeoKind::Column,
            confidence: 0.9,
            center: (4000.0, 0.0),
            bounds: (3800.0, -200.0, 4200.0, 200.0),
            length_m: 0.4,
            width_m: 0.4,
            area_m2: 0.16,
            label: "柱".into(),
            layer: "柱子".into(),
            ..Default::default()
        };
        let net = build_wall_network(&doc, &walls, &[], &[col], 3.0);
        // 无 endpoints 墙不进网络，但计入总长与 by_thickness（120 厚组）
        assert_eq!(net.segments.len(), 1, "{net:?}");
        assert!((net.total_centerline_m - 10.0).abs() < 1e-6);
        assert_eq!(net.by_thickness.len(), 2, "{:?}", net.by_thickness);
        assert!((net.by_thickness[0].0 - 0.12).abs() < 1e-9);
        assert!((net.by_thickness[0].1 - 2.0).abs() < 1e-6);
        assert!((net.by_thickness[1].1 - 8.0).abs() < 1e-6);
        // 柱重叠扣减 = 0.4 × 0.24 × 3.0
        assert!(
            (net.column_overlap_deduction_m3 - 0.4 * 0.24 * 3.0).abs() < 1e-9,
            "{}",
            net.column_overlap_deduction_m3
        );
    }

    #[test]
    fn cross_junction_no_double_count() {
        // 十字：横墙 8m 贯通，竖墙 6m 在横墙两侧净长 2.88+2.88
        let doc = make_doc(0.001);
        let walls = vec![
            wall((0.0, 3000.0), (8000.0, 3000.0)),
            wall((4000.0, 0.0), (4000.0, 6000.0)),
        ];
        let net = build_wall_network(&doc, &walls, &[], &[], 3.0);
        assert_eq!(net.segments.len(), 3, "{net:?}");
        assert!(
            (net.total_centerline_m - (8.0 + 6.0 - 0.24)).abs() < 1e-6,
            "{}",
            net.total_centerline_m
        );
    }

    #[test]
    fn mounted_thickness_grouping_and_unmounted_listed() {
        // 240 外墙 + 120 内墙：门挂 120、窗挂 240、远处外窗未挂载
        let doc = make_doc(0.001);
        let mut inner = wall((0.0, 3000.0), (8000.0, 3000.0));
        inner.width_m = 0.12;
        let walls = vec![wall((0.0, 0.0), (8000.0, 0.0)), inner];
        let openings = vec![
            opening(
                GeoKind::Window,
                (2000.0, 0.0),
                1.5,
                Some(("C1515", 1500.0, 1500.0)),
            ),
            opening(
                GeoKind::Door,
                (4000.0, 3000.0),
                0.9,
                Some(("M0921", 900.0, 2100.0)),
            ),
            // 未挂载外窗：距两墙均 >0.6m
            opening(
                GeoKind::Window,
                (6000.0, 1500.0),
                3.0,
                Some(("C3015", 3000.0, 1500.0)),
            ),
        ];
        let net = build_wall_network(&doc, &walls, &openings, &[], 3.0);
        // 扣减只含挂载洞口：窗 2.25×0.24 + 门 1.89×0.12
        let expect = 2.25 * 0.24 + 1.89 * 0.12;
        assert!(
            (net.opening_deduction_m3 - expect).abs() < 1e-9,
            "{} vs {expect}",
            net.opening_deduction_m3
        );
        // 按挂载墙厚分组面积（升序）：120 组门洞、240 组窗洞
        assert_eq!(net.mounted_opening_area_by_thickness.len(), 2);
        assert!((net.mounted_opening_area_by_thickness[0].0 - 0.12).abs() < 1e-9);
        assert!((net.mounted_opening_area_by_thickness[0].1 - 1.89).abs() < 1e-9);
        assert!((net.mounted_opening_area_by_thickness[1].0 - 0.24).abs() < 1e-9);
        assert!((net.mounted_opening_area_by_thickness[1].1 - 2.25).abs() < 1e-9);
        // 挂载洞口带墙厚与来源下标，app 可精确回填
        let mounted: Vec<&WallOpening> = net
            .segments
            .iter()
            .flat_map(|s| s.openings.iter())
            .collect();
        assert_eq!(mounted.len(), 2);
        let door = mounted
            .iter()
            .find(|o| o.spec_code.as_deref() == Some("M0921"))
            .unwrap();
        assert_eq!(door.wall_thickness_m, Some(0.12));
        assert_eq!(door.source_index, Some(1));
        // 未挂载外窗单列：无墙厚、来源下标可回填标 unmounted
        assert_eq!(net.unmounted_openings.len(), 1);
        let un = &net.unmounted_openings[0];
        assert_eq!(un.spec_code.as_deref(), Some("C3015"));
        assert_eq!(un.wall_thickness_m, None);
        assert_eq!(un.source_index, Some(2));
        assert!((un.width_m * un.height_m - 4.5).abs() < 1e-9);
    }
}

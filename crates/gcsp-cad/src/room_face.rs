//! 房间围合求面（评审步骤6）：墙中心线在交点处打断建平面图，
//! 半边角度遍历求面，剔除外无限面与过小面，得到房间净面积/
//! 净周长（地面/天棚/踢脚计量口径）。
//!
//! 口径说明：
//! - 面多边形为墙**中心线**围合面（`polygon/center/bounds` 为
//!   图纸原始坐标，画布定位用）；
//! - 净面积/净周长按内边线近似：中心线面面积 A、周长 P，平均
//!   半墙厚 h（各边墙厚按边长加权），角部修正系数
//!   k = Σ tan(转角/2)（矩形 k=4），则净面积 ≈ A − P·h + k·h²、
//!   净周长 ≈ P − 2k·h。各边墙厚不同时以加权平均近似；
//!   例：8×6m 外墙中心线、内墙居中、墙厚 240，两间房净面积
//!   合计 = (8−0.24)(6−0.24) − 0.24(6−0.24) ≈ 43.32m²；
//! - 共线墙段间隙 ≤3.0m 按门窗洞口桥接围合（门洞/窗洞处墙线
//!   中断但房间仍围合）；开放式大开口（>3m 或非共线）不桥接，
//!   两空间合并为一面——开放平面误分/误合需人工核对；
//! - 悬挂墙端桥接（beta.28，真图覆盖率 10–28% 诊断：走廊墙/
//!   门边短墙段常未被识别为墙候选，隔墙端悬挂在横墙前
//!   1.0–2.4m，悬垂剪枝会整段删掉隔墙致房间合并/漏气；
//!   外墙大窗洞共线间隙 3.15–6.5m 超 3.0m 上限致整排房间
//!   不闭合）：求面前对悬挂端（端点不在任何其他墙段上）做
//!   三类保守桥接——共线相对端间隙 ≤3.6m 直接连、3.6–7.0m
//!   须有中间隔墙脚落在连线上（外墙线证据，无脚的庭院/开放
//!   缺口不连）；近距端点 ≤0.6m 吸附连（转角两墙各短一截）；
//!   悬挂端沿墙向延伸 ≤2.4m 到最近横墙（T 形接头/门边缺段，
//!   墙段本身 ≥0.6m、目标墙段 ≥0.5m、夹角 sin≥0.25、延伸
//!   不穿墙）。局限：开放平面中伸出 ≥0.6m 的半隔墙若距对面
//!   墙 ≤2.4m 会把空间分开（总面积基本不变，房间数/周长
//!   需人工核对）；家具/楼梯不产生墙候选，不参与桥接；
//! - 房间名取落在面内的图纸文字（非标注类内容：纯数字尺寸、
//!   门窗编号、天窗/门/窗构件文字、标注/标高等不作房名，
//!   门厅等 legit 复合名保留），无则「房间N」；轴线/设备编号
//!   噪声（F/S/DT9/FM1/GZ1 等纯 ASCII 编号，beta.27）同样
//!   不作房名，见 [`is_room_name_noise`]；
//! - 房间覆盖率自检（beta.27）：[`check_room_coverage`] 以外墙
//!   候选包围盒估算图幅建筑面积，房间净面积占比 <60% 警告
//!   漏房间（不拿图框面积冒充建筑面积）。
//! - `door_width_total_m` 为落在该面边界附近（≤0.45m）的门宽
//!   合计（规格宽优先），踢脚线按净周长扣实际门宽用；内墙门
//!   同时计入两侧房间（两侧踢脚都扣）；
//! - `bridged_length_m`（beta.29）为该面边界上桥接虚拟段总长：
//!   共线合并跨越的门窗洞口间隙、悬挂端共线桥接/近距吸附整段、
//!   悬挂端沿墙向延伸部分，凡落在该面边界上的都计入（内墙
//!   桥接段两侧房间都计，同门宽口径）；转角/T 交点 ≤0.5m 的
//!   交点延伸属正常补齐不计。供上层判断围合可信度/扣减
//!   虚拟墙面，桥接越长越需人工核对；
//! - `opening_area_m2` 为落在该面边界附近（≤0.45m）的门窗洞口
//!   面积合计（宽取规格宽优先、否则几何长；高取规格高优先、
//!   否则门 2.1m/窗 1.5m 默认），墙面抹灰/涂料按间扣洞口用；
//!   只计与该间相邻的门窗（不扣全图洞口），内墙门窗同时计入
//!   两侧房间（两侧墙面都扣）。
//!
//! 已知局限：面内有独立柱/墙岛（洞）时净面积未扣岛面积；
//! 墙线不闭合（缺墙/开口过大）的空间求不出面。

use crate::CadDocument;
use crate::geometry::{GeoCandidate, GeoKind, doc_scale, parse_door_window_spec};
use crate::wall_network::{
    CenterSeg, Pt, add, cross, dist, dot, extend_segments_to_intersections,
    merge_collinear_segments, mul, point_segment_closest, sub, unit, wall_center_segments,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// 一个房间面。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoomFace {
    /// 房间名（面内文字命名，无则「房间N」）
    pub name: String,
    /// 中心线围合面多边形顶点（图纸原始坐标，逆时针，不重复首点）
    pub polygon: Vec<(f64, f64)>,
    /// 净面积（m²，内边线口径，见模块文档）
    pub net_area_m2: f64,
    /// 净周长（m，内边线口径，未扣门宽）
    pub net_perimeter_m: f64,
    /// 该面边界上门宽合计（m，踢脚扣减用）
    pub door_width_total_m: f64,
    /// 该面边界上门窗洞口面积合计（m²，墙面扣洞口用；口径见模块文档）
    #[serde(default)]
    pub opening_area_m2: f64,
    /// 该面边界上桥接虚拟段总长（m，beta.29；口径见模块文档）。
    /// 无桥接为 0，旧数据默认 0。
    #[serde(default)]
    pub bridged_length_m: f64,
    /// 面形心（图纸原始坐标）
    pub center: (f64, f64),
    /// 面范围 (min_x, min_y, max_x, max_y)（图纸原始坐标）
    pub bounds: (f64, f64, f64, f64),
}

/// 共线间隙桥接上限（米）：门窗洞口最大按 3.0m 桥接围合。
const BRIDGE_MAX_GAP_M: f64 = 3.0;
/// 悬挂端共线桥接自由间隙上限（米，beta.28）：大窗洞可达
/// 3.6m，略放宽于合并桥接的 3.0m（真图外墙间隙 3.15/3.25m）。
const COLLINEAR_FREE_GAP_M: f64 = 3.6;
/// 悬挂端共线桥接证据间隙上限（米，beta.28）：超过自由间隙
/// 须有中间隔墙脚落在连线上才桥接（整段外墙缺失但隔墙脚
/// 标出外墙线；无脚的庭院/开放缺口不桥接）。
const COLLINEAR_EVIDENCE_GAP_M: f64 = 7.0;
/// 近距悬挂端点吸附上限（米，beta.28）：转角两墙各短一截时
/// 两端点相距 ≤0.6m 直接连。
const SNAP_MAX_DIST_M: f64 = 0.6;
/// 悬挂墙端沿墙向延伸上限（米，beta.28）：门洞+门边缺段/
/// 走廊墙缺失时隔墙端距横墙可达 2.4m（真图悬挂端射线距离
/// 集中在 2.0/2.4m）。
const RAY_EXTEND_MAX_M: f64 = 2.4;
/// 过小面剔除阈值（净面积 m²）：柱井/管道井碎面不作房间。
const MIN_ROOM_NET_AREA_M2: f64 = 1.0;
/// 门窗落在面边界上的判定距离（米，门铰/插入点到中心线边）。
const OPENING_ON_BOUNDARY_TOL_M: f64 = 0.45;

/// 房间围合求面。`walls` 为墙候选（无 endpoints 者按 bounds
/// 长轴推导中心线，斜墙推导不出则跳过），`openings` 为门窗候选
/// （门用于门宽合计，门窗都用于洞口面积合计；围合桥接不依赖
/// 门窗候选，窗洞同样桥接）。签名类型与旧版 `doors` 相同，
/// 仅语义扩为门窗：调用方应传门+窗候选（只传门则洞口面积
/// 只含门）。
pub fn detect_room_faces(
    doc: &CadDocument,
    walls: &[GeoCandidate],
    openings: &[GeoCandidate],
) -> Vec<RoomFace> {
    let scale = doc_scale(doc);
    let (segs, _fallback) = wall_center_segments(walls, scale, true);
    // 共线桥接（门窗洞口）+ 交点延伸，再桥接一轮吸收延伸产生的小间隙
    let bridge = |gap: f64, _mid: Pt, _dir: Pt| gap <= BRIDGE_MAX_GAP_M;
    let segs = merge_collinear_segments(segs, &bridge);
    let mut segs = segs;
    extend_segments_to_intersections(&mut segs);
    let segs = merge_collinear_segments(segs, &bridge);
    let mut segs: Vec<CenterSeg> = segs.into_iter().filter(|s| s.len() > 0.05).collect();
    // beta.28 悬挂墙端桥接（共线大间隙/近距吸附/沿墙向延伸），
    // 在打断建图前补齐 T 形接头与外墙缺段，见模块文档
    bridge_dangling_ends(&mut segs);
    if segs.is_empty() {
        return Vec::new();
    }

    // ---- 在交点处打断建平面图 ----
    let edges = build_planar_edges(&segs);
    let edges = prune_dangling(edges);
    if edges.is_empty() {
        return Vec::new();
    }

    // ---- 半边遍历求面（面在左手侧，逆时针为正面积内面）----
    let faces = traverse_faces(&edges);

    let opening_cands: Vec<&GeoCandidate> = openings
        .iter()
        .filter(|c| matches!(c.kind, GeoKind::Door | GeoKind::Window))
        .collect();

    let mut rooms: Vec<RoomFace> = Vec::new();
    for face in faces {
        let poly = &face.polygon_m;
        if poly.len() < 3 {
            continue;
        }
        let area = signed_area(poly);
        if area <= 0.0 {
            continue; // 外无限面（顺时针）与洞边界
        }
        let perimeter: f64 = (0..poly.len())
            .map(|i| dist(poly[i], poly[(i + 1) % poly.len()]))
            .sum();
        // 平均半墙厚（边长加权）与角部修正系数 k=Σtan(转角/2)
        let h = if perimeter > 1e-9 {
            face.edge_thickness_weighted / perimeter / 2.0
        } else {
            0.12
        };
        let k = corner_coeff(poly);
        let net_area = (area - perimeter * h + k * h * h).max(0.0);
        if net_area < MIN_ROOM_NET_AREA_M2 {
            continue;
        }
        let net_perimeter = (perimeter - 2.0 * k * h).max(0.0);
        let center_m = polygon_centroid(poly);
        let bounds_m = bounds_of(poly);

        // 门宽/洞口面积合计：门窗参考点（center/端点中点）距面
        // 边界 ≤0.45m 才计入该间；内墙门窗距两侧面边界都近，
        // 故同时计入两侧房间，外墙门窗只计相邻一间
        let mut door_width_total_m = 0.0;
        let mut opening_area_m2 = 0.0;
        for d in &opening_cands {
            let width = match d.spec_width_mm {
                Some(w) if w.is_finite() && w > 0.0 => w / 1000.0,
                _ => d.length_m,
            };
            if !width.is_finite() || width <= 0.0 {
                continue;
            }
            let height = match d.spec_height_mm {
                Some(h) if h.is_finite() && h > 0.0 => h / 1000.0,
                _ if d.kind == GeoKind::Door => 2.1,
                _ => 1.5,
            };
            let mut refs = vec![(d.center.0 * scale, d.center.1 * scale)];
            if let Some((a, b)) = d.endpoints {
                refs.push(((a.0 + b.0) / 2.0 * scale, (a.1 + b.1) / 2.0 * scale));
            }
            let near = refs.iter().any(|&p| {
                (0..poly.len()).any(|i| {
                    point_segment_closest(p, poly[i], poly[(i + 1) % poly.len()]).0
                        <= OPENING_ON_BOUNDARY_TOL_M
                })
            });
            if near {
                if d.kind == GeoKind::Door {
                    door_width_total_m += width;
                }
                opening_area_m2 += width * height;
            }
        }

        rooms.push(RoomFace {
            name: room_name_from_text(doc, scale, poly, center_m).unwrap_or_default(),
            polygon: poly.iter().map(|p| (p.0 / scale, p.1 / scale)).collect(),
            net_area_m2: net_area,
            net_perimeter_m: net_perimeter,
            door_width_total_m,
            opening_area_m2,
            bridged_length_m: face.bridged_length_m,
            center: (center_m.0 / scale, center_m.1 / scale),
            bounds: (
                bounds_m.0 / scale,
                bounds_m.1 / scale,
                bounds_m.2 / scale,
                bounds_m.3 / scale,
            ),
        });
    }

    // 确定性排序后给未命名房间编号
    rooms.sort_by(|x, y| {
        x.bounds
            .0
            .partial_cmp(&y.bounds.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(
                x.bounds
                    .1
                    .partial_cmp(&y.bounds.1)
                    .unwrap_or(std::cmp::Ordering::Equal),
            )
            .then(
                x.center
                    .0
                    .partial_cmp(&y.center.0)
                    .unwrap_or(std::cmp::Ordering::Equal),
            )
    });
    for (i, room) in rooms.iter_mut().enumerate() {
        if room.name.is_empty() {
            room.name = format!("房间{}", i + 1);
        }
    }
    rooms
}

/// 房间覆盖率警告阈值（与 gcsp-core 同口径）：低于此值警告漏房间。
pub const ROOM_COVERAGE_WARN_THRESHOLD: f64 = 0.60;

/// 房间覆盖率自检结果（数据层，app 据此提示/着色）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoomCoverageReport {
    pub room_count: usize,
    /// 房间净面积合计（m²）
    pub room_net_area_m2: f64,
    /// 图幅建筑面积估算（m²，最大墙簇包围盒）；无墙候选为 None
    #[serde(default)]
    pub estimated_building_area_m2: Option<f64>,
    /// 估算口径说明（如「最大墙簇包围盒 32.0×18.0m」）
    #[serde(default)]
    pub estimate_basis: String,
    /// 覆盖率 = 房间净面积 / 建筑面积估算；无估算为 None
    #[serde(default)]
    pub coverage_ratio: Option<f64>,
    pub threshold: f64,
    /// 覆盖率 <60%（或 >105%）时的警告文案
    #[serde(default)]
    pub warning: Option<String>,
}

/// 图幅建筑面积估算：最大连通墙簇 bounds 包围盒面积（外墙外包
/// 范围近似建筑平面占地；L 形平面会偏大，故只作覆盖率自检
/// 的粗估并在报告中明示口径）。无墙候选/范围异常返回 None，
/// 不拿图框/分幅面积冒充（图框含边距图签，必然误报）。
pub fn estimate_building_area_m2(
    doc: &CadDocument,
    walls: &[GeoCandidate],
) -> Option<(f64, String)> {
    let scale = doc_scale(doc);
    let boxes: Vec<(f64, f64, f64, f64)> = walls
        .iter()
        .filter(|c| c.kind == GeoKind::Wall)
        .map(|w| {
            (
                w.bounds.0.min(w.bounds.2),
                w.bounds.1.min(w.bounds.3),
                w.bounds.0.max(w.bounds.2),
                w.bounds.1.max(w.bounds.3),
            )
        })
        .filter(|b| [b.0, b.1, b.2, b.3].iter().all(|v| v.is_finite()))
        .collect();
    if boxes.is_empty() {
        return None;
    }
    // 最大连通墙簇：包围盒间距 ≤2m 的墙候选连成一簇，取墙段
    // 最多的一簇估算——裁幅边缘混入的邻幅墙碎片/远处标注墙
    // 不把包围盒撑大（真图整幅并集曾估到 2184m²）
    let gap_raw = if scale > 0.0 { 2.0 / scale } else { 2000.0 };
    let n = boxes.len();
    let mut parent: Vec<usize> = (0..n).collect();
    fn find(parent: &mut [usize], mut i: usize) -> usize {
        while parent[i] != i {
            parent[i] = parent[parent[i]];
            i = parent[i];
        }
        i
    }
    for i in 0..n {
        for j in (i + 1)..n {
            let (a, b) = (boxes[i], boxes[j]);
            if a.0 - gap_raw <= b.2
                && b.0 - gap_raw <= a.2
                && a.1 - gap_raw <= b.3
                && b.1 - gap_raw <= a.3
            {
                let (ri, rj) = (find(&mut parent, i), find(&mut parent, j));
                if ri != rj {
                    parent[ri] = rj;
                }
            }
        }
    }
    let mut clusters: std::collections::BTreeMap<usize, (usize, (f64, f64, f64, f64))> =
        std::collections::BTreeMap::new();
    for (i, b) in boxes.iter().enumerate() {
        let root = find(&mut parent, i);
        let e = clusters.entry(root).or_insert((0, *b));
        e.0 += 1;
        e.1.0 = e.1.0.min(b.0);
        e.1.1 = e.1.1.min(b.1);
        e.1.2 = e.1.2.max(b.2);
        e.1.3 = e.1.3.max(b.3);
    }
    let (_, b) = clusters.into_values().max_by_key(|(count, _)| *count)?;
    let (w_m, h_m) = ((b.2 - b.0) * scale, (b.3 - b.1) * scale);
    if w_m < 2.0 || h_m < 2.0 {
        return None;
    }
    Some((w_m * h_m, format!("最大墙簇包围盒 {w_m:.1}×{h_m:.1}m")))
}

/// 房间覆盖率自检：房间净面积合计 / 图幅建筑面积估算 <60%
/// 产生警告（漏房间/墙线未闭合/开放空间未求面，或估算偏大）；
/// >105% 警告房间重叠/估算偏小。`walls` 应为本幅墙候选
/// （与求面同一批），估算口径见 [`estimate_building_area_m2`]。
pub fn check_room_coverage(
    doc: &CadDocument,
    rooms: &[RoomFace],
    walls: &[GeoCandidate],
) -> RoomCoverageReport {
    let room_net_area_m2: f64 = rooms
        .iter()
        .map(|r| r.net_area_m2)
        .filter(|a| a.is_finite() && *a > 0.0)
        .sum();
    let estimate = estimate_building_area_m2(doc, walls);
    let (estimated_building_area_m2, estimate_basis) = match estimate {
        Some((area, basis)) => (Some(area), basis),
        None => (None, "无墙候选，无法估算建筑面积".to_string()),
    };
    let coverage_ratio = estimated_building_area_m2.map(|a| room_net_area_m2 / a);
    let warning = match (estimated_building_area_m2, coverage_ratio) {
        (Some(building), Some(ratio)) if ratio < ROOM_COVERAGE_WARN_THRESHOLD => Some(format!(
            "房间覆盖率自检：房间净面积合计 {room_net_area_m2:.2}m²（{} 间）仅为图幅建筑面积估算 {building:.2}m²（{estimate_basis}）的 {:.1}%，低于 60%——可能漏房间（墙线未闭合/开放空间未求面/只识别了部分平面）或建筑面积估算偏大，请复核房间识别完整性",
            rooms.len(),
            ratio * 100.0
        )),
        (Some(building), Some(ratio)) if ratio > 1.05 => Some(format!(
            "房间覆盖率自检：房间净面积合计 {room_net_area_m2:.2}m²（{} 间）为图幅建筑面积估算 {building:.2}m²（{estimate_basis}）的 {:.1}%，超过 105%——可能房间重叠重复计量或建筑面积估算偏小，请复核",
            rooms.len(),
            ratio * 100.0
        )),
        _ => None,
    };
    RoomCoverageReport {
        room_count: rooms.len(),
        room_net_area_m2,
        estimated_building_area_m2,
        estimate_basis,
        coverage_ratio,
        threshold: ROOM_COVERAGE_WARN_THRESHOLD,
        warning,
    }
}

/// 悬挂端清单：(段下标, 端 0/1, 端点)。端点距其他任一墙段
/// <0.02m 视为已连接（落在横墙上/与他端重合），不算悬挂。
fn dangling_ends(segs: &[CenterSeg]) -> Vec<(usize, usize, Pt)> {
    let mut out = Vec::new();
    for (i, s) in segs.iter().enumerate() {
        for (end, p) in [(0, s.a), (1, s.b)] {
            let connected = segs.iter().enumerate().any(|(j, o)| {
                j != i
                    && p.0 >= o.a.0.min(o.b.0) - 0.02
                    && p.0 <= o.a.0.max(o.b.0) + 0.02
                    && p.1 >= o.a.1.min(o.b.1) - 0.02
                    && p.1 <= o.a.1.max(o.b.1) + 0.02
                    && point_segment_closest(p, o.a, o.b).0 < 0.02
            });
            if !connected {
                out.push((i, end, p));
            }
        }
    }
    out
}

/// 两线段是否在内部相交（端点相触不算）：桥接线穿墙判定用。
fn segments_cross_interior(a: Pt, b: Pt, c: Pt, d: Pt) -> bool {
    let (ab, cd) = (sub(b, a), sub(d, c));
    let denom = cross(ab, cd);
    if denom.abs() < 1e-12 {
        return false;
    }
    let rel = sub(c, a);
    let t = cross(rel, cd) / denom;
    let s = cross(rel, ab) / denom;
    t > 0.001 && t < 0.999 && s > 0.001 && s < 0.999
}

/// beta.28 悬挂墙端桥接总入口：先共线大间隙、近距吸附，
/// 再两轮「沿墙向延伸 + 共线桥接」吸收延伸后新露出的相对端
/// （如延伸到横墙后另一侧共线端才对齐）。只动求面用的中心线
/// 副本，不影响墙网络计量长度。
fn bridge_dangling_ends(segs: &mut Vec<CenterSeg>) {
    collinear_dangling_bridges(segs);
    snap_dangling_ends(segs);
    for _ in 0..2 {
        let extended = extend_dangling_ends(segs);
        let bridged = collinear_dangling_bridges(segs);
        if extended == 0 && bridged == 0 {
            break;
        }
    }
}

/// 共线相对悬挂端桥接：两端相向（各自墙向与连线夹角余弦
/// >0.98，即基本共线相对）且间隙 ≤3.6m 直接连；3.6–7.0m
/// 须两端墙段均 ≥1.0m 且有中间隔墙脚（任一墙段端点距连线
/// <0.2m、落在间隙中段）作为外墙线证据才连。按间隙从小到
/// 大贪心配对，每端只用一次。返回新增桥接段数。
fn collinear_dangling_bridges(segs: &mut Vec<CenterSeg>) -> usize {
    let dang = dangling_ends(segs);
    let outward = |i: usize, end: usize| {
        let d = segs[i].dir();
        if end == 0 { mul(d, -1.0) } else { d }
    };
    let mut cand: Vec<(f64, usize, usize)> = Vec::new();
    for a in 0..dang.len() {
        let (ia, ea, pa) = dang[a];
        for b in (a + 1)..dang.len() {
            let (ib, eb, pb) = dang[b];
            if ia == ib {
                continue;
            }
            let gap = dist(pa, pb);
            if !(0.02..=COLLINEAR_EVIDENCE_GAP_M).contains(&gap) {
                continue;
            }
            let u = unit(sub(pb, pa));
            if dot(outward(ia, ea), u) <= 0.98 || dot(outward(ib, eb), mul(u, -1.0)) <= 0.98 {
                continue;
            }
            if gap > COLLINEAR_FREE_GAP_M {
                if segs[ia].len() < 1.0 || segs[ib].len() < 1.0 {
                    continue;
                }
                // 中间隔墙脚证据：任一墙段端点落在连线中段附近
                let has_foot = segs.iter().any(|s| {
                    [s.a, s.b].iter().any(|&p| {
                        let t = dot(sub(p, pa), u);
                        t > 0.3 && t < gap - 0.3 && cross(sub(p, pa), u).abs() < 0.2
                    })
                });
                if !has_foot {
                    continue;
                }
            }
            cand.push((gap, a, b));
        }
    }
    cand.sort_by(|x, y| x.0.partial_cmp(&y.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut used = vec![false; dang.len()];
    let mut added = Vec::new();
    for (_, a, b) in cand {
        if used[a] || used[b] {
            continue;
        }
        used[a] = true;
        used[b] = true;
        let (ia, _, pa) = dang[a];
        let (ib, _, pb) = dang[b];
        added.push(CenterSeg {
            a: pa,
            b: pb,
            thickness_m: (segs[ia].thickness_m + segs[ib].thickness_m) / 2.0,
            layer: segs[ia].layer.clone(),
            bridged_spans: vec![(pa, pb)], // 整段为桥接虚拟段
        });
    }
    let n = added.len();
    segs.extend(added);
    n
}

/// 近距悬挂端点吸附：相距 ≤0.6m 的两悬挂端直接连（转角两墙
/// 各短一截、墙端错位小缺口）。连线不得穿过其他墙段内部；
/// 按距离从小到大贪心配对，每端只用一次。返回新增段数。
fn snap_dangling_ends(segs: &mut Vec<CenterSeg>) -> usize {
    let dang = dangling_ends(segs);
    let mut cand: Vec<(f64, usize, usize)> = Vec::new();
    for a in 0..dang.len() {
        for b in (a + 1)..dang.len() {
            if dang[a].0 == dang[b].0 {
                continue;
            }
            let d = dist(dang[a].2, dang[b].2);
            if d > 0.02 && d <= SNAP_MAX_DIST_M {
                cand.push((d, a, b));
            }
        }
    }
    cand.sort_by(|x, y| x.0.partial_cmp(&y.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut used = vec![false; dang.len()];
    let mut added = Vec::new();
    for (_, a, b) in cand {
        if used[a] || used[b] {
            continue;
        }
        let (ia, _, pa) = dang[a];
        let (ib, _, pb) = dang[b];
        let crosses = segs
            .iter()
            .enumerate()
            .any(|(j, o)| j != ia && j != ib && segments_cross_interior(pa, pb, o.a, o.b));
        if crosses {
            continue;
        }
        used[a] = true;
        used[b] = true;
        added.push(CenterSeg {
            a: pa,
            b: pb,
            thickness_m: segs[ia].thickness_m.min(segs[ib].thickness_m),
            layer: segs[ia].layer.clone(),
            bridged_spans: vec![(pa, pb)], // 整段为吸附虚拟段
        });
    }
    let n = added.len();
    segs.extend(added);
    n
}

/// 悬挂墙端沿墙向延伸：端点沿本墙方向射线在 ≤2.4m 内命中
/// 最近横墙（夹角 sin≥0.25、命中点落在目标段 ±0.3m 内，容
/// 转角目标墙也短一截）则把端点延伸到命中点，补齐 T 形
/// 接头/门边缺段。本墙段须 ≥0.6m（短桩/家具状短段不延伸）、
/// 目标墙段须 ≥0.5m、延伸线不得穿过其他墙段内部（浅角
/// 穿墙时放弃该端）。返回延伸端数。
fn extend_dangling_ends(segs: &mut [CenterSeg]) -> usize {
    let dang = dangling_ends(segs);
    let mut extended = 0;
    for (i, end, p) in dang {
        if segs[i].len() < 0.6 {
            continue;
        }
        let d = segs[i].dir();
        let out = if end == 0 { mul(d, -1.0) } else { d };
        let mut best: Option<(f64, Pt)> = None;
        for (j, o) in segs.iter().enumerate() {
            if j == i || o.len() < 0.5 {
                continue;
            }
            // 包围盒预过滤：命中点在端点 2.4m 内且落在目标段
            // ±0.3m，目标包围盒外扩 2.7m 不含端点则不可能
            if p.0 < o.a.0.min(o.b.0) - 2.7
                || p.0 > o.a.0.max(o.b.0) + 2.7
                || p.1 < o.a.1.min(o.b.1) - 2.7
                || p.1 > o.a.1.max(o.b.1) + 2.7
            {
                continue;
            }
            let dj = o.dir();
            let denom = cross(out, dj);
            if denom.abs() < 0.25 {
                continue; // 近平行（共线情形由共线桥接处理）
            }
            let rel = sub(o.a, p);
            let t = cross(rel, dj) / denom;
            let s = cross(rel, out) / denom;
            if t > 0.02 && t <= RAY_EXTEND_MAX_M && s >= -0.3 && s <= o.len() + 0.3 {
                if best.map(|(bt, _)| t < bt).unwrap_or(true) {
                    best = Some((t, add(p, mul(out, t))));
                }
            }
        }
        if let Some((_, hit)) = best {
            let crosses = segs
                .iter()
                .enumerate()
                .any(|(j, o)| j != i && segments_cross_interior(p, hit, o.a, o.b));
            if crosses {
                continue;
            }
            // 延伸部分记为桥接虚拟段（beta.29）
            segs[i].bridged_spans.push((p, hit));
            if end == 0 {
                segs[i].a = hit;
            } else {
                segs[i].b = hit;
            }
            extended += 1;
        }
    }
    extended
}

struct Face {
    polygon_m: Vec<Pt>,
    /// Σ 边长×墙厚（求加权平均墙厚用）
    edge_thickness_weighted: f64,
    /// 该面边界上桥接虚拟段总长（m，beta.29）
    bridged_length_m: f64,
}

/// 平面图边（节点坐标米制 + 墙厚 + 本边内桥接虚拟长）。
#[derive(Clone, Copy)]
struct Edge {
    a: Pt,
    b: Pt,
    thickness_m: f64,
    /// 本边长度中由桥接虚拟段覆盖的部分（m，≤边长）
    bridged_m: f64,
}

/// 墙中心线段在全部交点（交叉/T 形/共线重叠端点）处打断，
/// 生成平面图边集（节点按 1mm 量化合并，重复边去重）。
fn build_planar_edges(segs: &[CenterSeg]) -> Vec<Edge> {
    // 每段的打断参数 t（沿段长，米）
    let mut splits: Vec<Vec<f64>> = segs.iter().map(|s| vec![0.0, s.len()]).collect();
    for i in 0..segs.len() {
        for j in (i + 1)..segs.len() {
            let (si, sj) = (&segs[i], &segs[j]);
            // beta.26 包围盒预过滤：不相交的段无交点可打断
            if si.a.0.min(si.b.0) > sj.a.0.max(sj.b.0) + 0.01
                || sj.a.0.min(sj.b.0) > si.a.0.max(si.b.0) + 0.01
                || si.a.1.min(si.b.1) > sj.a.1.max(sj.b.1) + 0.01
                || sj.a.1.min(sj.b.1) > si.a.1.max(si.b.1) + 0.01
            {
                continue;
            }
            let (di, dj) = (si.dir(), sj.dir());
            let denom = cross(di, dj);
            if denom.abs() < 0.035 {
                // 平行：共线重叠时以对方端点投影打断
                let normal = (-di.1, di.0);
                if dot(sub(sj.a, si.a), normal).abs() > 0.01 {
                    continue;
                }
                for p in [sj.a, sj.b] {
                    let t = dot(sub(p, si.a), di);
                    if t > 0.001 && t < si.len() - 0.001 {
                        splits[i].push(t);
                    }
                }
                for p in [si.a, si.b] {
                    let t = dot(sub(p, sj.a), dj);
                    if t > 0.001 && t < sj.len() - 0.001 {
                        splits[j].push(t);
                    }
                }
                continue;
            }
            let rel = sub(sj.a, si.a);
            let ti = cross(rel, dj) / cross(di, dj);
            let tj = cross(rel, di) / cross(di, dj);
            if ti >= -0.001 && ti <= si.len() + 0.001 && tj >= -0.001 && tj <= sj.len() + 0.001 {
                splits[i].push(ti.clamp(0.0, si.len()));
                splits[j].push(tj.clamp(0.0, sj.len()));
            }
        }
    }

    let mut node_index: HashMap<(i64, i64), usize> = HashMap::new();
    let mut nodes: Vec<Pt> = Vec::new();
    let mut node_of = |p: Pt, nodes: &mut Vec<Pt>| -> usize {
        let key = ((p.0 * 1000.0).round() as i64, (p.1 * 1000.0).round() as i64);
        *node_index.entry(key).or_insert_with(|| {
            nodes.push(p);
            nodes.len() - 1
        })
    };
    let mut edge_map: HashMap<(usize, usize), Edge> = HashMap::new();
    for (i, s) in segs.iter().enumerate() {
        let d = s.dir();
        let mut ts = splits[i].clone();
        ts.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        ts.dedup_by(|a, b| (*a - *b).abs() < 0.001);
        for w in ts.windows(2) {
            if w[1] - w[0] < 0.001 {
                continue;
            }
            let pa = add(s.a, mul(d, w[0]));
            let pb = add(s.a, mul(d, w[1]));
            let (na, nb) = (node_of(pa, &mut nodes), node_of(pb, &mut nodes));
            if na == nb {
                continue;
            }
            // 本子边 [w0,w1] 与该段虚拟子段（投影到段方向）的
            // 重叠长即虚拟部分；虚拟段可能略偏离段线（合并横向
            // 加权），只按纵向投影计
            let bridged_m: f64 = s
                .bridged_spans
                .iter()
                .map(|&(va, vb)| {
                    let (ta, tb) = (dot(sub(va, s.a), d), dot(sub(vb, s.a), d));
                    let (lo, hi) = (ta.min(tb), ta.max(tb));
                    (hi.min(w[1]) - lo.max(w[0])).max(0.0)
                })
                .sum::<f64>()
                .min(w[1] - w[0]);
            let key = (na.min(nb), na.max(nb));
            let e = edge_map.entry(key).or_insert(Edge {
                a: nodes[na],
                b: nodes[nb],
                thickness_m: s.thickness_m,
                bridged_m,
            });
            e.thickness_m = e.thickness_m.max(s.thickness_m);
            // 同边由多段重合产生时取虚拟长最小者：任一段是真墙
            // 则该边有真墙覆盖，不算虚拟
            e.bridged_m = e.bridged_m.min(bridged_m);
        }
    }
    edge_map.into_values().collect()
}

/// 迭代剪除悬垂边（度为 1 的节点）：伸入房间的墙头/未闭合残段
/// 不参与围合，剪掉后不污染面周长。
fn prune_dangling(mut edges: Vec<Edge>) -> Vec<Edge> {
    loop {
        let key = |p: Pt| ((p.0 * 1000.0).round() as i64, (p.1 * 1000.0).round() as i64);
        let mut degree: HashMap<(i64, i64), usize> = HashMap::new();
        for e in &edges {
            *degree.entry(key(e.a)).or_insert(0) += 1;
            *degree.entry(key(e.b)).or_insert(0) += 1;
        }
        let before = edges.len();
        edges.retain(|e| degree[&key(e.a)] > 1 && degree[&key(e.b)] > 1);
        if edges.len() == before {
            return edges;
        }
    }
}

/// 半边角度遍历求全部面：每条无向边拆两条有向半边，在节点处
/// 按角度排序，下一半边取「反向边在逆时针序中的前一条」，
/// 使遍历面恒在左手侧（内面逆时针正面积，外面顺时针负面积）。
fn traverse_faces(edges: &[Edge]) -> Vec<Face> {
    // 节点量化索引
    let key = |p: Pt| ((p.0 * 1000.0).round() as i64, (p.1 * 1000.0).round() as i64);
    let mut node_index: HashMap<(i64, i64), usize> = HashMap::new();
    let mut nodes: Vec<Pt> = Vec::new();
    let mut idx_of = |p: Pt| -> usize {
        *node_index.entry(key(p)).or_insert_with(|| {
            nodes.push(p);
            nodes.len() - 1
        })
    };
    // 半边：(from, to, thickness, bridged_m)
    let mut half: Vec<(usize, usize, f64, f64)> = Vec::new();
    for e in edges {
        let (a, b) = (idx_of(e.a), idx_of(e.b));
        if a == b {
            continue;
        }
        half.push((a, b, e.thickness_m, e.bridged_m));
        half.push((b, a, e.thickness_m, e.bridged_m));
    }
    // 每节点出边按角度升序
    let mut outgoing: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];
    for (h, &(from, _, _, _)) in half.iter().enumerate() {
        outgoing[from].push(h);
    }
    for outs in outgoing.iter_mut() {
        outs.sort_by(|&x, &y| {
            let ang = |h: usize| {
                let (f, t, _, _) = half[h];
                let d = sub(nodes[t], nodes[f]);
                d.1.atan2(d.0)
            };
            ang(x)
                .partial_cmp(&ang(y))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
    }
    // 半边 h 的下一条：在 h.to 处取反向边（h^1）在角度序中的前一条
    let next_of = |h: usize| -> usize {
        let to = half[h].1;
        let outs = &outgoing[to];
        let rev = h ^ 1;
        let pos = outs.iter().position(|&x| x == rev).unwrap_or(0);
        outs[(pos + outs.len() - 1) % outs.len()]
    };

    let mut visited = vec![false; half.len()];
    let mut faces = Vec::new();
    for start in 0..half.len() {
        if visited[start] {
            continue;
        }
        let mut polygon = Vec::new();
        let mut weighted = 0.0;
        let mut bridged = 0.0;
        let mut h = start;
        loop {
            if visited[h] {
                break;
            }
            visited[h] = true;
            let (from, to, thickness, bridged_m) = half[h];
            polygon.push(nodes[from]);
            weighted += dist(nodes[from], nodes[to]) * thickness;
            bridged += bridged_m;
            h = next_of(h);
            if h == start {
                break;
            }
            if polygon.len() > half.len() + 2 {
                break; // 防御：异常图不死循环
            }
        }
        if polygon.len() >= 3 {
            faces.push(Face {
                polygon_m: polygon,
                edge_thickness_weighted: weighted,
                bridged_length_m: bridged,
            });
        }
    }
    faces
}

fn signed_area(poly: &[Pt]) -> f64 {
    let mut s = 0.0;
    for i in 0..poly.len() {
        let (x1, y1) = poly[i];
        let (x2, y2) = poly[(i + 1) % poly.len()];
        s += x1 * y2 - x2 * y1;
    }
    s / 2.0
}

fn polygon_centroid(poly: &[Pt]) -> Pt {
    let area = signed_area(poly);
    if area.abs() < 1e-12 {
        let n = poly.len() as f64;
        return (
            poly.iter().map(|p| p.0).sum::<f64>() / n,
            poly.iter().map(|p| p.1).sum::<f64>() / n,
        );
    }
    let (mut cx, mut cy) = (0.0, 0.0);
    for i in 0..poly.len() {
        let (x1, y1) = poly[i];
        let (x2, y2) = poly[(i + 1) % poly.len()];
        let f = x1 * y2 - x2 * y1;
        cx += (x1 + x2) * f;
        cy += (y1 + y2) * f;
    }
    (cx / (6.0 * area), cy / (6.0 * area))
}

fn bounds_of(poly: &[Pt]) -> (f64, f64, f64, f64) {
    let mut b = (
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    );
    for &(x, y) in poly {
        b.0 = b.0.min(x);
        b.1 = b.1.min(y);
        b.2 = b.2.max(x);
        b.3 = b.3.max(y);
    }
    b
}

/// 角部修正系数 k = Σ tan(转角/2)：内偏移 h 的面积/周长修正用
/// （矩形 4、L 形 4、正 n 边形 n·tan(π/n)）。
fn corner_coeff(poly: &[Pt]) -> f64 {
    let n = poly.len();
    let mut k = 0.0;
    for i in 0..n {
        let prev = poly[(i + n - 1) % n];
        let cur = poly[i];
        let next = poly[(i + 1) % n];
        let d1 = unit(sub(cur, prev));
        let d2 = unit(sub(next, cur));
        if d1 == (0.0, 0.0) || d2 == (0.0, 0.0) {
            continue;
        }
        let turn = cross(d1, d2).atan2(dot(d1, d2));
        k += (turn / 2.0).tan();
    }
    k
}

fn point_in_polygon(p: Pt, poly: &[Pt]) -> bool {
    // 边界上视为内
    for i in 0..poly.len() {
        if point_segment_closest(p, poly[i], poly[(i + 1) % poly.len()]).0 < 0.01 {
            return true;
        }
    }
    let mut inside = false;
    for i in 0..poly.len() {
        let (x1, y1) = poly[i];
        let (x2, y2) = poly[(i + 1) % poly.len()];
        if (y1 > p.1) != (y2 > p.1) {
            let x_at = x1 + (p.1 - y1) / (y2 - y1) * (x2 - x1);
            if p.0 < x_at {
                inside = !inside;
            }
        }
    }
    inside
}

/// 文字是否为标注类内容（不作房名）：纯数字/尺寸、门窗编号、
/// 天窗/门/窗类构件文字（天窗、窗、门、防火门、窗洞等落在面内
/// 也不是房名；门厅/门廊/门房/门卫室等 legit 房间复合名保留）、
/// 标高/比例/轴线/标注等标注词、钢筋平法符号。
/// 房名噪声判定（beta.27）：轴线/设备/门窗编号（F、S、DT9、
/// FM1、GZ1、M0921 等纯 ASCII 编号）、纯数字尺寸、标注词、
/// 门/窗构件文字都不是房名；WC/KTV 与中文房名保留。
/// 与 gcsp-core `is_room_name_noise` 同口径（cad 不依赖 core）。
pub fn is_room_name_noise(text: &str) -> bool {
    is_annotation_text(text)
}

fn is_annotation_text(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() || t.chars().count() > 24 {
        return true;
    }
    // 单字中文（丙/上/下等标注字）不是房名
    if t.chars().count() == 1 {
        return true;
    }
    // 纯 ASCII 编号噪声：F/S/DT9/FM1/GZ1/A101（WC/KTV 保留）
    if t.is_ascii()
        && t.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_/.".contains(c))
        && t.chars().any(|c| c.is_ascii_alphabetic())
    {
        return !matches!(t.to_ascii_uppercase().as_str(), "WC" | "KTV");
    }
    if parse_door_window_spec(t).is_some() {
        return true;
    }
    // 纯数字/标点/单位（尺寸标注 3600、3.600、±0.000、12.5m²）
    let has_cjk = t.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c));
    if !has_cjk
        && t.chars()
            .all(|c| c.is_ascii_digit() || ".,+-±:：/×xX*()（）mM²㎡ ".contains(c))
    {
        return true;
    }
    const ANNO_WORDS: &[&str] = &[
        "标高",
        "比例",
        "轴线",
        "轴网",
        "图名",
        "图框",
        "详图",
        "大样",
        "节点",
        "剖面",
        "立面",
        "平面图",
        "说明",
        "备注",
        "标注",
        "引注",
        "尺寸",
        "做法",
        "材料",
        "墙厚",
        "层高",
        "净高",
        "天窗",
        "门窗",
        "门洞",
        "窗洞",
        "窗户",
        "窗台",
        "高度",
        "算起",
        "调整",
        "加厚",
        "完成面",
        "Φ",
        "φ",
    ];
    if ANNO_WORDS.iter().any(|w| t.contains(w)) {
        return true;
    }
    // 门/窗类构件文字不作房名（门、窗、防火门、推拉窗、卧室门…）；
    // legit 房间复合名含门厅/门廊/门房/门卫者保留（如入户门厅）
    const ROOM_COMPOUNDS_WITH_DOOR: &[&str] = &["门厅", "门廊", "门房", "门卫"];
    if (t.contains('门') || t.contains('窗'))
        && !ROOM_COMPOUNDS_WITH_DOOR.iter().any(|w| t.contains(w))
    {
        return true;
    }
    false
}

const ROOM_KEYWORDS: &[&str] = &[
    "客厅",
    "卧室",
    "餐厅",
    "厨房",
    "卫生间",
    "洗手间",
    "阳台",
    "玄关",
    "书房",
    "衣帽",
    "储藏",
    "走廊",
    "过道",
    "楼梯间",
    "办公室",
    "会议室",
    "大堂",
    "前台",
    "接待",
    "休息",
    "活动",
    "健身",
    "茶水",
    "配电",
    "机房",
    "车库",
    "仓库",
    "车间",
    "教室",
    "宿舍",
    "病房",
    "诊室",
    "露台",
    "房间",
    "厅",
    "房",
    "室",
    "厨",
    "卫",
];

/// 面内文字命名：落在面内、非标注类的文字中，含房间关键词者优先，
/// 其次距形心最近者。文字图层本身不排除（房名常在 TEXT 层，
/// 以内容判标注类）。
fn room_name_from_text(doc: &CadDocument, scale: f64, poly: &[Pt], center_m: Pt) -> Option<String> {
    let mut best: Option<(bool, f64, String)> = None;
    for item in &doc.text_items {
        let text = item.text.trim();
        if is_annotation_text(text) {
            continue;
        }
        let p = (item.x * scale, item.y * scale);
        if !point_in_polygon(p, poly) {
            continue;
        }
        let has_keyword = ROOM_KEYWORDS.iter().any(|k| text.contains(k));
        let d = dist(p, center_m);
        let better = match &best {
            None => true,
            Some((bk, bd, _)) => (has_keyword && !bk) || (has_keyword == *bk && d < *bd),
        };
        if better {
            best = Some((has_keyword, d, text.to_string()));
        }
    }
    best.map(|(_, _, name)| name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wall_network::build_wall_network;
    use crate::{CadPrimitive, CadTextItem, ImportDiagnostics, LayerStat};
    use std::collections::BTreeMap;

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

    /// 金样两间房图纸（mm）：外墙中心线 8×6m、内墙居中、墙厚 240，
    /// 南墙窗洞 1500（窗线填充）、内墙门洞 900（弧+门扇），
    /// 两房间文字命名。墙双线在洞口处中断，靠跨洞连通/桥接围合。
    fn golden_doc() -> CadDocument {
        let mut prims = Vec::new();
        // 南墙（y=±120，窗洞 x=1000..2500）
        for y in [-120.0, 120.0] {
            prims.push(line("墙体", 0.0, y, 1000.0, y));
            prims.push(line("墙体", 2500.0, y, 8000.0, y));
        }
        // 窗线（3 条平行线 + 两端 jamb）
        for y in [-80.0, 0.0, 80.0] {
            prims.push(line("门窗", 1000.0, y, 2500.0, y));
        }
        prims.push(line("门窗", 1000.0, -120.0, 1000.0, 120.0));
        prims.push(line("门窗", 2500.0, -120.0, 2500.0, 120.0));
        // 北墙 y=5880/6120
        for y in [5880.0, 6120.0] {
            prims.push(line("墙体", 0.0, y, 8000.0, y));
        }
        // 西墙 x=±120、东墙 x=7880/8120
        for x in [-120.0, 120.0] {
            prims.push(line("墙体", x, 0.0, x, 6000.0));
        }
        for x in [7880.0, 8120.0] {
            prims.push(line("墙体", x, 0.0, x, 6000.0));
        }
        // 内墙 x=3880/4120，门洞 y=2550..3450
        for x in [3880.0, 4120.0] {
            prims.push(line("墙体", x, 120.0, x, 2550.0));
            prims.push(line("墙体", x, 3450.0, x, 5880.0));
        }
        // 门：铰点 (4000,2550)，弧半径 900 + 门扇
        prims.push(CadPrimitive::Arc {
            layer: "门窗".into(),
            cx: 4000.0,
            cy: 2550.0,
            r: 900.0,
            start_deg: 0.0,
            end_deg: 90.0,
            color_idx: 7,
            block_instance: None,
        });
        prims.push(line("门窗", 4000.0, 2550.0, 4900.0, 2550.0));

        let mut layers = BTreeMap::new();
        for name in ["墙体", "门窗"] {
            layers.insert(
                name.to_string(),
                LayerStat {
                    layer_name: name.to_string(),
                    visible: true,
                    ..Default::default()
                },
            );
        }
        CadDocument {
            display_name: "golden".into(),
            source_sha256: "test".into(),
            primitives: prims,
            layers,
            bounds: (-120.0, -120.0, 8120.0, 6120.0),
            view_bounds: None,
            raw_entity_count: 0,
            diagnostics: ImportDiagnostics::default(),
            note: String::new(),
            scale: 0.001,
            unit_source: Default::default(),
            unit_label: "mm".into(),
            insunits_code: None,
            block_instances: Vec::new(),
            text_items: vec![
                CadTextItem {
                    layer: "TEXT".into(),
                    text: "客厅".into(),
                    x: 2000.0,
                    y: 3000.0,
                    block_instance: None,
                },
                CadTextItem {
                    layer: "TEXT".into(),
                    text: "卧室".into(),
                    x: 6000.0,
                    y: 3000.0,
                    block_instance: None,
                },
                // 标注类文字不应作房名
                CadTextItem {
                    layer: "标注".into(),
                    text: "3600".into(),
                    x: 2000.0,
                    y: 3200.0,
                    block_instance: None,
                },
            ],
            underlay: None,
        }
    }

    #[test]
    fn golden_two_rooms_wall_network_and_faces() {
        // 金样口径：外墙中心线 8×6、内墙居中、墙厚 240、门 900 窗 1500。
        // 墙网络中心线 = 外墙周长 2×(8+6) + 内墙净长 (6−0.24) = 33.76m；
        // 洞口扣减 = (0.9×2.1 + 1.5×1.5)×0.24（门/窗无规格编号，
        // 高取默认门 2.1/窗 1.5）；房间 2 个，净面积合计
        // (8−0.24)(6−0.24) − 0.24(6−0.24) ≈ 43.32m²（内边线口径）。
        let doc = golden_doc();
        let cands = crate::geometry::detect_geometry_candidates(&doc);
        let walls: Vec<_> = cands
            .iter()
            .filter(|c| c.kind == GeoKind::Wall)
            .cloned()
            .collect();
        let openings: Vec<_> = cands
            .iter()
            .filter(|c| matches!(c.kind, GeoKind::Door | GeoKind::Window))
            .cloned()
            .collect();
        let doors: Vec<_> = cands
            .iter()
            .filter(|c| c.kind == GeoKind::Door)
            .cloned()
            .collect();
        assert_eq!(doors.len(), 1, "{cands:?}");
        assert_eq!(
            openings
                .iter()
                .filter(|c| c.kind == GeoKind::Window)
                .count(),
            1,
            "{cands:?}"
        );

        let net = build_wall_network(&doc, &walls, &openings, &[], 3.0);
        assert!(
            (net.total_centerline_m - 33.76).abs() < 0.01,
            "中心线合计 {} != 33.76，segments={:?}",
            net.total_centerline_m,
            net.segments
        );
        let expect_deduction = (0.9 * 2.1 + 1.5 * 1.5) * 0.24;
        assert!(
            (net.opening_deduction_m3 - expect_deduction).abs() < 1e-6,
            "{} vs {expect_deduction}",
            net.opening_deduction_m3
        );

        let rooms = detect_room_faces(&doc, &walls, &openings);
        assert_eq!(rooms.len(), 2, "{rooms:?}");
        let total_net: f64 = rooms.iter().map(|r| r.net_area_m2).sum();
        let expect_area = (8.0 - 0.24) * (6.0 - 0.24) - 0.24 * (6.0 - 0.24);
        assert!(
            (total_net - expect_area).abs() <= 0.6,
            "净面积合计 {total_net} vs {expect_area}"
        );
        // 文字命名 + 每间净周长 (3.76+5.76)×2=19.04、门宽各扣 0.9
        let names: Vec<&str> = rooms.iter().map(|r| r.name.as_str()).collect();
        assert!(
            names.contains(&"客厅") && names.contains(&"卧室"),
            "{names:?}"
        );
        for r in &rooms {
            assert!(
                (r.net_perimeter_m - 19.04).abs() < 0.05,
                "{} {}",
                r.name,
                r.net_perimeter_m
            );
            assert!(
                (r.door_width_total_m - 0.9).abs() < 1e-6,
                "{} 门宽 {}",
                r.name,
                r.door_width_total_m
            );
        }
        // 洞口面积按间：客厅 = 南窗 1.5×1.5 + 内墙门 0.9×2.1 = 4.14，
        // 卧室只有内墙门 1.89（窗不扣到卧室，内墙门两侧都扣）
        let living = rooms.iter().find(|r| r.name == "客厅").unwrap();
        let bedroom = rooms.iter().find(|r| r.name == "卧室").unwrap();
        assert!(
            (living.opening_area_m2 - 4.14).abs() < 1e-6,
            "客厅洞口 {}",
            living.opening_area_m2
        );
        assert!(
            (bedroom.opening_area_m2 - 1.89).abs() < 1e-6,
            "卧室洞口 {}",
            bedroom.opening_area_m2
        );
    }

    #[test]
    fn room_name_filters_skylight_door_window_annotation_text() {
        // 天窗/窗/门/标注类文字不作房名；legit 房间名保留
        for t in [
            "天窗",
            "窗",
            "门",
            "防火门",
            "推拉窗",
            "卧室门",
            "门窗",
            "窗洞",
            "标注",
            "尺寸标注",
            "文字标注",
            "标高",
            "C1515",
            "3600",
        ] {
            assert!(is_annotation_text(t), "{t} 应过滤");
        }
        for t in ["客厅", "卧室", "门厅", "入户门厅", "门卫室", "卫生间"] {
            assert!(!is_annotation_text(t), "{t} 应保留");
        }

        // 面内只有天窗/门/窗/标注文字（且距形心最近）：回退「房间1」，
        // 不得把构件/标注文字当房名
        let mut doc = CadDocument {
            text_items: Vec::new(),
            ..golden_doc()
        };
        for (text, x, y) in [
            ("天窗", 2000.0, 1500.0),
            ("门", 2100.0, 1500.0),
            ("窗", 1900.0, 1500.0),
            ("标注", 2000.0, 1600.0),
        ] {
            doc.text_items.push(CadTextItem {
                layer: "TEXT".into(),
                text: text.into(),
                x,
                y,
                block_instance: None,
            });
        }
        let wall = |a: Pt, b: Pt| GeoCandidate {
            kind: GeoKind::Wall,
            confidence: 0.9,
            center: ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0),
            bounds: (a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1)),
            length_m: dist(a, b) / 1000.0,
            width_m: 0.24,
            label: "墙".into(),
            layer: "墙体".into(),
            endpoints: Some((a, b)),
            ..Default::default()
        };
        let walls = vec![
            wall((0.0, 0.0), (4000.0, 0.0)),
            wall((4000.0, 0.0), (4000.0, 3000.0)),
            wall((4000.0, 3000.0), (0.0, 3000.0)),
            wall((0.0, 3000.0), (0.0, 0.0)),
        ];
        let rooms = detect_room_faces(&doc, &walls, &[]);
        assert_eq!(rooms.len(), 1, "{rooms:?}");
        assert_eq!(rooms[0].name, "房间1");

        // 面内有 legit 房名时正常命名（天窗文字不抢名）
        doc.text_items.push(CadTextItem {
            layer: "TEXT".into(),
            text: "门厅".into(),
            x: 500.0,
            y: 500.0,
            block_instance: None,
        });
        let rooms = detect_room_faces(&doc, &walls, &[]);
        assert_eq!(rooms[0].name, "门厅");
    }

    #[test]
    fn unnamed_room_and_small_face_filtered() {
        // 单间 4×3 中心线、墙厚 240，无文字 → 房间1；
        // 另有一个 0.8×0.8 小闭合面（净面积 <1m²）被剔除
        let doc = CadDocument {
            text_items: Vec::new(),
            ..golden_doc()
        };
        let wall = |a: Pt, b: Pt| GeoCandidate {
            kind: GeoKind::Wall,
            confidence: 0.9,
            center: ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0),
            bounds: (a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1)),
            length_m: dist(a, b) / 1000.0,
            width_m: 0.24,
            label: "墙".into(),
            layer: "墙体".into(),
            endpoints: Some((a, b)),
            ..Default::default()
        };
        let walls = vec![
            wall((0.0, 0.0), (4000.0, 0.0)),
            wall((4000.0, 0.0), (4000.0, 3000.0)),
            wall((4000.0, 3000.0), (0.0, 3000.0)),
            wall((0.0, 3000.0), (0.0, 0.0)),
            // 小井道 800×800（独立闭合）
            wall((6000.0, 0.0), (6800.0, 0.0)),
            wall((6800.0, 0.0), (6800.0, 800.0)),
            wall((6800.0, 800.0), (6000.0, 800.0)),
            wall((6000.0, 800.0), (6000.0, 0.0)),
        ];
        let rooms = detect_room_faces(&doc, &walls, &[]);
        assert_eq!(rooms.len(), 1, "{rooms:?}");
        assert_eq!(rooms[0].name, "房间1");
        // 净面积 (4−0.24)(3−0.24)=10.3776
        assert!(
            (rooms[0].net_area_m2 - 3.76 * 2.76).abs() < 0.01,
            "{}",
            rooms[0].net_area_m2
        );
        assert_eq!(rooms[0].door_width_total_m, 0.0);
        assert_eq!(rooms[0].opening_area_m2, 0.0);
    }

    #[test]
    fn opening_area_per_room_not_whole_drawing() {
        // 两间房各有自己的门窗 + 一道内墙门：洞口面积只计与该间
        // 相邻者，不得把全图洞口扣到每一间；内墙门两侧都计。
        // 左间：南门 0.9（无规格，高默认 2.1）=1.89
        //       南窗规格 1.2×1.2（几何长 1.5，规格优先）=1.44
        //       内墙门 0.9×2.1=1.89，合计 5.22
        // 右间：南门规格 1.0×2.1（几何长 0.9，规格优先）=2.10
        //       北窗 1.8（无规格，高默认 1.5）=2.70
        //       内墙门 1.89，合计 6.69
        // 全图洞口（内墙门只计一次）=10.02，两间都不得等于它。
        let doc = CadDocument {
            text_items: Vec::new(),
            ..golden_doc()
        };
        let wall = |a: Pt, b: Pt| GeoCandidate {
            kind: GeoKind::Wall,
            confidence: 0.9,
            center: ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0),
            bounds: (a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1)),
            length_m: dist(a, b) / 1000.0,
            width_m: 0.24,
            label: "墙".into(),
            layer: "墙体".into(),
            endpoints: Some((a, b)),
            ..Default::default()
        };
        let walls = vec![
            wall((0.0, 0.0), (8000.0, 0.0)),
            wall((8000.0, 0.0), (8000.0, 6000.0)),
            wall((8000.0, 6000.0), (0.0, 6000.0)),
            wall((0.0, 6000.0), (0.0, 0.0)),
            wall((4000.0, 0.0), (4000.0, 6000.0)),
        ];
        let opening =
            |kind: GeoKind, center: Pt, length_m: f64, spec: Option<(f64, f64)>| -> GeoCandidate {
                GeoCandidate {
                    kind,
                    confidence: 0.9,
                    center,
                    bounds: (center.0, center.1, center.0, center.1),
                    length_m,
                    label: "门窗".into(),
                    layer: "门窗".into(),
                    spec_width_mm: spec.map(|(w, _)| w),
                    spec_height_mm: spec.map(|(_, h)| h),
                    ..Default::default()
                }
            };
        let openings = vec![
            opening(GeoKind::Door, (1000.0, 0.0), 0.9, None),
            opening(GeoKind::Window, (2500.0, 0.0), 1.5, Some((1200.0, 1200.0))),
            opening(GeoKind::Door, (5500.0, 0.0), 0.9, Some((1000.0, 2100.0))),
            opening(GeoKind::Window, (6500.0, 6000.0), 1.8, None),
            opening(GeoKind::Door, (4000.0, 3000.0), 0.9, None),
        ];
        let rooms = detect_room_faces(&doc, &walls, &openings);
        assert_eq!(rooms.len(), 2, "{rooms:?}");
        let left = rooms.iter().find(|r| r.center.0 < 4000.0).unwrap();
        let right = rooms.iter().find(|r| r.center.0 > 4000.0).unwrap();
        assert!(
            (left.opening_area_m2 - 5.22).abs() < 1e-6,
            "左间洞口 {} != 5.22",
            left.opening_area_m2
        );
        assert!(
            (right.opening_area_m2 - 6.69).abs() < 1e-6,
            "右间洞口 {} != 6.69",
            right.opening_area_m2
        );
        // 门宽只计门（窗不进踢脚扣减）：左 0.9+0.9，右规格 1.0+0.9
        assert!(
            (left.door_width_total_m - 1.8).abs() < 1e-6,
            "{}",
            left.door_width_total_m
        );
        assert!(
            (right.door_width_total_m - 1.9).abs() < 1e-6,
            "{}",
            right.door_width_total_m
        );
    }

    #[test]
    fn room_name_noise_codes_and_coverage_warning() {
        // 编号噪声不作房名（真图 F/S/DT9/FM1/GZ1），真房名保留
        for t in ["F", "S", "DT9", "DT2", "FM1", "GZ1", "M0921"] {
            assert!(is_room_name_noise(t), "{t} 应为噪声");
        }
        for t in ["客厅", "门厅", "卫生间", "WC", "合用前室"] {
            assert!(!is_room_name_noise(t), "{t} 应保留");
        }
        // 面内只有编号噪声文字时回退「房间1」，不拿 F/FM1 当房名
        let mut doc = CadDocument {
            text_items: Vec::new(),
            ..golden_doc()
        };
        for (text, x, y) in [
            ("F", 2000.0, 1500.0),
            ("FM1", 2100.0, 1500.0),
            ("S", 1900.0, 1500.0),
        ] {
            doc.text_items.push(CadTextItem {
                layer: "TEXT".into(),
                text: text.into(),
                x,
                y,
                block_instance: None,
            });
        }
        let wall = |a: Pt, b: Pt| GeoCandidate {
            kind: GeoKind::Wall,
            confidence: 0.9,
            center: ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0),
            bounds: (a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1)),
            length_m: dist(a, b) / 1000.0,
            width_m: 0.24,
            label: "墙".into(),
            layer: "墙体".into(),
            endpoints: Some((a, b)),
            ..Default::default()
        };
        // 命名：4×3 小间内只有编号噪声 → 房间1
        let small_walls = vec![
            wall((0.0, 0.0), (4000.0, 0.0)),
            wall((4000.0, 0.0), (4000.0, 3000.0)),
            wall((4000.0, 3000.0), (0.0, 3000.0)),
            wall((0.0, 3000.0), (0.0, 0.0)),
        ];
        let rooms = detect_room_faces(&doc, &small_walls, &[]);
        assert_eq!(rooms.len(), 1, "{rooms:?}");
        assert_eq!(rooms[0].name, "房间1");
        // 覆盖率：外墙 20×10m 包围盒估算 200m²，房间净面积
        // 只有约 10m²（漏房间情形）→ <60% 警告
        let outer_walls = vec![
            wall((0.0, 0.0), (20000.0, 0.0)),
            wall((20000.0, 0.0), (20000.0, 10000.0)),
            wall((20000.0, 10000.0), (0.0, 10000.0)),
            wall((0.0, 10000.0), (0.0, 0.0)),
        ];
        let report = check_room_coverage(&doc, &rooms, &outer_walls);
        assert_eq!(report.estimated_building_area_m2, Some(200.0));
        assert!(report.coverage_ratio.unwrap() < 0.60, "{report:?}");
        let w = report.warning.expect("应警告漏房间");
        assert!(w.contains("低于 60%") && w.contains("包围盒"), "{w}");
        // 无墙候选不估算、不误报
        let report = check_room_coverage(&doc, &rooms, &[]);
        assert!(report.estimated_building_area_m2.is_none());
        assert!(report.warning.is_none());
    }

    /// beta.28 桥接测试用墙候选（中心线端点 mm、墙厚 240）。
    fn wall_seg(a: Pt, b: Pt) -> GeoCandidate {
        GeoCandidate {
            kind: GeoKind::Wall,
            confidence: 0.9,
            center: ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0),
            bounds: (a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1)),
            length_m: dist(a, b) / 1000.0,
            width_m: 0.24,
            label: "墙".into(),
            layer: "墙体".into(),
            endpoints: Some((a, b)),
            ..Default::default()
        }
    }

    #[test]
    fn dangling_partition_extends_to_cross_wall() {
        // T 形接头缺段：4×3 外墙 + 中间隔墙只到 y=1.8m，距北墙
        // 1.2m 悬挂（门边/走廊墙缺失情形）。旧版悬垂剪枝删掉
        // 隔墙只求出 1 间；beta.28 沿墙向延伸到北墙求出 2 间，
        // 每间中心线 2×3、净面积 6−10×0.12+4×0.12²=4.8576。
        let doc = CadDocument {
            text_items: Vec::new(),
            ..golden_doc()
        };
        let walls = vec![
            wall_seg((0.0, 0.0), (4000.0, 0.0)),
            wall_seg((4000.0, 0.0), (4000.0, 3000.0)),
            wall_seg((4000.0, 3000.0), (0.0, 3000.0)),
            wall_seg((0.0, 3000.0), (0.0, 0.0)),
            wall_seg((2000.0, 0.0), (2000.0, 1800.0)),
        ];
        let rooms = detect_room_faces(&doc, &walls, &[]);
        assert_eq!(rooms.len(), 2, "{rooms:?}");
        for r in &rooms {
            assert!((r.net_area_m2 - 4.8576).abs() < 0.01, "{}", r.net_area_m2);
        }
        // 短桩（0.4m，家具/短墙头状）不延伸：不把大间误分
        let mut walls2 = walls[..4].to_vec();
        walls2.push(wall_seg((2000.0, 1300.0), (2000.0, 1700.0)));
        let rooms = detect_room_faces(&doc, &walls2, &[]);
        assert_eq!(rooms.len(), 1, "{rooms:?}");
    }

    #[test]
    fn collinear_facade_gap_with_partition_foot_bridges() {
        // 外墙整段缺失：10×3，南墙只剩两端各 2m 墙段（共线
        // 间隙 6m >3.6m 自由上限），中间隔墙脚落在南墙线上
        // 作为外墙线证据 → 桥接求出 2 间 5×3。
        let doc = CadDocument {
            text_items: Vec::new(),
            ..golden_doc()
        };
        let walls = vec![
            wall_seg((0.0, 0.0), (2000.0, 0.0)),
            wall_seg((8000.0, 0.0), (10000.0, 0.0)),
            wall_seg((10000.0, 0.0), (10000.0, 3000.0)),
            wall_seg((10000.0, 3000.0), (0.0, 3000.0)),
            wall_seg((0.0, 3000.0), (0.0, 0.0)),
            wall_seg((5000.0, 0.0), (5000.0, 3000.0)),
        ];
        let rooms = detect_room_faces(&doc, &walls, &[]);
        assert_eq!(rooms.len(), 2, "{rooms:?}");
        // 无隔墙脚证据的 6m 共线缺口（庭院/开放缺口）不桥接：
        // 南向不闭合，求不出房间，不得误围室外
        let walls_no_foot = walls[..5].to_vec();
        let rooms = detect_room_faces(&doc, &walls_no_foot, &[]);
        assert_eq!(rooms.len(), 0, "{rooms:?}");
        // 大窗洞共线间隙 3.4m（>旧 3.0m 上限、≤3.6m）自由桥接
        let walls_window = vec![
            wall_seg((0.0, 0.0), (300.0, 0.0)),
            wall_seg((3700.0, 0.0), (4000.0, 0.0)),
            wall_seg((4000.0, 0.0), (4000.0, 3000.0)),
            wall_seg((4000.0, 3000.0), (0.0, 3000.0)),
            wall_seg((0.0, 3000.0), (0.0, 0.0)),
        ];
        let rooms = detect_room_faces(&doc, &walls_window, &[]);
        assert_eq!(rooms.len(), 1, "{rooms:?}");
    }

    #[test]
    fn bridged_length_recorded_per_room() {
        // beta.29：桥接虚拟段总长按间记录
        let doc = CadDocument {
            text_items: Vec::new(),
            ..golden_doc()
        };
        // 完整闭合无桥接 → 0
        let walls = vec![
            wall_seg((0.0, 0.0), (4000.0, 0.0)),
            wall_seg((4000.0, 0.0), (4000.0, 3000.0)),
            wall_seg((4000.0, 3000.0), (0.0, 3000.0)),
            wall_seg((0.0, 3000.0), (0.0, 0.0)),
        ];
        let rooms = detect_room_faces(&doc, &walls, &[]);
        assert_eq!(rooms.len(), 1, "{rooms:?}");
        assert_eq!(rooms[0].bridged_length_m, 0.0);

        // 南墙门洞间隙 0.9m 共线合并桥接 → 虚拟长 0.9
        let walls = vec![
            wall_seg((0.0, 0.0), (1500.0, 0.0)),
            wall_seg((2400.0, 0.0), (4000.0, 0.0)),
            wall_seg((4000.0, 0.0), (4000.0, 3000.0)),
            wall_seg((4000.0, 3000.0), (0.0, 3000.0)),
            wall_seg((0.0, 3000.0), (0.0, 0.0)),
        ];
        let rooms = detect_room_faces(&doc, &walls, &[]);
        assert_eq!(rooms.len(), 1, "{rooms:?}");
        assert!(
            (rooms[0].bridged_length_m - 0.9).abs() < 0.01,
            "{}",
            rooms[0].bridged_length_m
        );

        // 悬挂隔墙延伸 1.2m 到北墙：内墙虚拟段两侧房间都计 1.2
        let walls = vec![
            wall_seg((0.0, 0.0), (4000.0, 0.0)),
            wall_seg((4000.0, 0.0), (4000.0, 3000.0)),
            wall_seg((4000.0, 3000.0), (0.0, 3000.0)),
            wall_seg((0.0, 3000.0), (0.0, 0.0)),
            wall_seg((2000.0, 0.0), (2000.0, 1800.0)),
        ];
        let rooms = detect_room_faces(&doc, &walls, &[]);
        assert_eq!(rooms.len(), 2, "{rooms:?}");
        for r in &rooms {
            assert!(
                (r.bridged_length_m - 1.2).abs() < 0.01,
                "{}",
                r.bridged_length_m
            );
        }

        // 大窗洞共线间隙 3.4m 悬挂端桥接整段虚拟 → 3.4
        let walls = vec![
            wall_seg((0.0, 0.0), (300.0, 0.0)),
            wall_seg((3700.0, 0.0), (4000.0, 0.0)),
            wall_seg((4000.0, 0.0), (4000.0, 3000.0)),
            wall_seg((4000.0, 3000.0), (0.0, 3000.0)),
            wall_seg((0.0, 3000.0), (0.0, 0.0)),
        ];
        let rooms = detect_room_faces(&doc, &walls, &[]);
        assert_eq!(rooms.len(), 1, "{rooms:?}");
        assert!(
            (rooms[0].bridged_length_m - 3.4).abs() < 0.01,
            "{}",
            rooms[0].bridged_length_m
        );

        // 近距吸附整段虚拟：两悬挂端斜距 √(0.3²+0.3²)≈0.424m，
        // bridge_dangling_ends 后虚拟子段总长即吸附段长
        let seg = |a: Pt, b: Pt| CenterSeg {
            a,
            b,
            thickness_m: 0.24,
            layer: "墙体".into(),
            bridged_spans: Vec::new(),
        };
        let mut segs = vec![seg((0.0, 0.0), (2.0, 0.0)), seg((2.3, 0.3), (2.3, 2.0))];
        bridge_dangling_ends(&mut segs);
        let bridged_total: f64 = segs
            .iter()
            .flat_map(|s| s.bridged_spans.iter())
            .map(|&(a, b)| dist(a, b))
            .sum();
        assert!((bridged_total - 0.4243).abs() < 0.01, "{bridged_total}");

        // 旧数据无 bridged_length_m 字段 → serde 默认 0
        let old: RoomFace = serde_json::from_str(
            r#"{"name":"房间1","polygon":[[0.0,0.0],[1.0,0.0],[1.0,1.0]],"net_area_m2":1.0,"net_perimeter_m":4.0,"door_width_total_m":0.0,"center":[0.5,0.5],"bounds":[0.0,0.0,1.0,1.0]}"#,
        )
        .unwrap();
        assert_eq!(old.bridged_length_m, 0.0);
    }

    #[test]
    fn corner_short_walls_snap_together() {
        // 转角两墙各短 0.4m：北墙到 x=3.6、东墙到 y=2.6，两
        // 悬挂端相距 0.57m（沿墙向延伸命中点超出目标段 0.4m
        // >0.3m 容差，靠近距吸附连）→ 围合 1 间。
        let doc = CadDocument {
            text_items: Vec::new(),
            ..golden_doc()
        };
        let walls = vec![
            wall_seg((0.0, 0.0), (4000.0, 0.0)),
            wall_seg((4000.0, 0.0), (4000.0, 2600.0)),
            wall_seg((3600.0, 3000.0), (0.0, 3000.0)),
            wall_seg((0.0, 3000.0), (0.0, 0.0)),
        ];
        let rooms = detect_room_faces(&doc, &walls, &[]);
        assert_eq!(rooms.len(), 1, "{rooms:?}");
        // 净面积接近完整 4×3 中心线 (4−0.24)(3−0.24)=10.38，
        // 切角损失 <0.2
        assert!(
            (rooms[0].net_area_m2 - 10.3776).abs() < 0.25,
            "{}",
            rooms[0].net_area_m2
        );
        // 本例实际由 ≤0.5m 交点延伸闭合转角（两墙各延 0.4m 到
        // 交点），属正常补齐不计桥接虚拟长（beta.29 口径）
        assert_eq!(rooms[0].bridged_length_m, 0.0);
    }
}

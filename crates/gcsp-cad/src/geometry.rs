//! 几何构件识别：不依赖图层名，仅凭图元形状识别墙 / 柱 / 门 / 窗候选，
//! 与图层分类（`classify_layer_category`）合并：图层类别与几何判读一致时
//! 置信度加成；共线相邻的碎墙段先合并为一条长墙（见
//! `merge_collinear_walls`），最终按「同类且中心距 < 0.3m 或
//! bounds IoU > 0.5」去重，保留置信度高者。图层名只用于加成/排除（轴线、标注层不参与），
//! 不作为识别依据——图层叫 "0" 的双线墙同样能被识别。
//!
//! 坐标与单位约定（与 `ClosedRegionItem` 一致，便于画布定位/拾取）：
//! - `center` / `bounds` 为图纸原始坐标（bounds = min_x, min_y, max_x, max_y）；
//! - `length_m` / `width_m` / `area_m2` 为米制量测，经 `doc.scale` 换算；
//! - 下文所有尺寸阈值均为米制等效值（图纸 mm 时即 100–400mm 等）。
//!
//! 识别规则（评审步骤4核心规则）：
//! - 墙：平行双线，间距 0.099–0.401m（名义墙厚 100–400mm，含 1mm 浮点/绘图容差），投影重叠长度 ≥ 0.6m 且 ≥ 短线长的 50%；
//!   闭合矩形环（长边 ≥ 0.6m、短边 0.099–0.401m 的细长环）也判墙。
//!   两线之间还有别的平行线（且重叠充分）时外侧对不配对；≥3 条等距
//!   平行线判楼梯踏步/填充不判墙（双线同属墙图层时豁免）；同一线段
//!   的同一区间只能被一个墙/双线窗候选使用（按置信度贪心占用，
//!   不重叠区间可复用）；墙厚须落在常用值 ±15mm 内才有加成，容差外
//!   显著降置信度到默认勾选阈值（0.60）以下，候选保留供人工核对；
//!   墙厚分组归并另按最近常用厚 ≤30mm（270→250、320→300）并在
//!   标签标「待核对」，远离常用厚保留原厚同样标待核对；单段墙长
//!   >60m 疑轴线/图框长线，置信度封顶 0.55 不默认勾选；轴线/图框
//!   图层（AXIS/GRID/DOTE/图框/边框/BORDER 等）不判墙。
//! - 柱：闭合四边形/矩形环（边长 0.2–1.5m）、四条直线围成的矩形、
//!   直径 0.2–1.5m 的圆、以及同尺寸范围的闭合环（ClosedRegionItem）。
//!   家具/楼梯等明确非结构图层上的矩形不判柱；剪力墙/混凝土墙/
//!   砖墙等墙图层（分类 `Wall`/`ConcreteWall` 且无柱图层）上的
//!   矩形/长条不判柱，长条（长 ≥0.6m、短边 ≤0.6m、长宽比 ≥1.5）
//!   改判墙（剪力墙层即混凝土墙），方矩形只抑制不另报；细长条
//!   （短边 ≤0.401m、长宽比 ≥3）即使图层未知也判墙不判柱。
//!   柱图层上的短矩形正常判柱。图层未知（未吻合柱图层）时柱
//!   置信度封顶 0.55，默认不勾选，柱图层上正常高置信。墙/柱候选
//!   同位置重叠时按图层类别取舍（见 `suppress_cross_kind`）。
//! - 门：半径 0.6–1.5m 的弧（扫掠角 45°–135°）+ 一端连在弧心（门铰）
//!   且长度 ≈ 半径的门扇直线；`center` 取门铰（弧心）。
//! - 窗：≥3 条平行短线（长 0.5–3.2m、相邻间距 0.025–0.25m、总跨度
//!   0.06–0.45m、端部基本对齐）；或门窗图层上的平行双短线。
//! - 补充：名称可辨门/窗/柱的图块实例（M0921、KZ1 等命名惯例）生成
//!   低置信候选。beta.15 起图块已在导入时展开，块内闭合矩形/门弧等
//!   几何直接参与识别，候选带来源实例 `block_instance`；同一实例的
//!   图块名候选在已有同类几何候选时被抑制，与 `block_counts` 实例
//!   计数只计一次（防重复计量）。
//!
//! 已知局限：门弧若被打散成多段线近似则识别不到；两条平行短线且不在
//! 门窗图层时判墙不判窗（与短墙段几何上不可区分）；未知图层上的家具
//! 平行线若间距恰为常用墙厚，几何上与真墙不可区分，仍可能默认勾选
//! （靠图层指认 UI 解决，不在本模块范围）。结果为「候选」而非定论，
//! 置信度供界面排序/人工确认，默认勾选阈值见 `DEFAULT_CHECK_CONFIDENCE`。

use crate::{CadDocument, CadPrimitive, ComponentCategory, LayerSemantic, classify_layer_category};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// 几何识别的构件类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum GeoKind {
    Wall,
    Column,
    Door,
    Window,
}

impl GeoKind {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Wall => "墙体",
            Self::Column => "柱子",
            Self::Door => "门",
            Self::Window => "窗",
        }
    }
    fn sort_order(&self) -> u8 {
        match self {
            Self::Wall => 0,
            Self::Column => 1,
            Self::Door => 2,
            Self::Window => 3,
        }
    }
}

/// 墙材质判定（beta.5）：仅 `kind == GeoKind::Wall` 时有意义。
/// 判定须有可解释证据（图层名/S-结构参照轮廓重合/墙厚+与柱
/// 相连等，见 `GeoCandidate::material_basis`），证据不足标
/// [`WallMaterialClass::Unassigned`]（待指认），不得默认冒充砌体。
/// 与 core `WallMaterial` 对应：Masonry→Masonry、
/// ShearWall→ShearWall、ConcreteWall→Concrete、
/// Unassigned→Unknown（单独分部标待核对，不进砌体量）。
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, Default,
)]
pub enum WallMaterialClass {
    /// 砌筑砖墙/砌块填充墙
    Masonry,
    /// 混凝土剪力墙
    ShearWall,
    /// 混凝土墙（非剪力墙名义，如混凝土/砼墙图层）
    ConcreteWall,
    /// 待指认：证据不足，不乱判（旧数据/非墙候选默认）
    #[default]
    Unassigned,
}

impl WallMaterialClass {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Masonry => "砌体",
            Self::ShearWall => "混凝土剪力墙",
            Self::ConcreteWall => "混凝土墙",
            Self::Unassigned => "待指认",
        }
    }
    /// 是否混凝土类（与 `is_concrete_wall` 同步口径）
    pub fn is_concrete(&self) -> bool {
        matches!(self, Self::ShearWall | Self::ConcreteWall)
    }
}

/// 一个几何识别候选。`center`/`bounds` 为图纸原始坐标，
/// `length_m`/`width_m`/`area_m2` 为米制：
/// - 墙：length = 重叠段长，width = 双线间距（墙厚），area = length×width；
/// - 柱：length = 长边，width = 短边，area = 截面面积；
/// - 门：length = width = 门扇宽（弧半径），area = 0；
/// - 窗：length = 窗宽（平行线长），width = 平行线总跨度，area = length×width。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GeoCandidate {
    pub kind: GeoKind,
    /// 置信度 0..=1（已含图层吻合加成）
    pub confidence: f64,
    pub center: (f64, f64),
    pub bounds: (f64, f64, f64, f64),
    pub length_m: f64,
    pub area_m2: f64,
    pub width_m: f64,
    pub label: String,
    pub layer: String,
    /// 来源图块实例索引（beta.15 图块展开）：候选由某图块实例的展开
    /// 几何识别出、或由该实例的块名生成时为 Some。计量防重复：同一
    /// 实例既按 block_counts 计数又生成几何候选时只计一次——图块名
    /// 候选（`is_block_name_candidate`）在同实例同类已有几何候选时
    /// 被抑制；界面按块计数计量时应排除已有几何候选的实例（或反之）。
    /// 旧数据/顶层几何为 None。
    #[serde(default)]
    pub block_instance: Option<usize>,
    /// 是否仅由图块名/图层生成的低置信候选（无几何证据）；
    /// 同实例同类几何候选存在时被去重抑制。
    #[serde(default)]
    pub is_block_name_candidate: bool,
    /// 构件轴线/洞口两端（图纸原始坐标，与 `center`/`bounds` 同系）：
    /// 墙 = 中心线两端，门 = 洞口两端（铰点到扇端），
    /// 窗 = 平行线两端（中心线两端）。柱、仅图块名候选（方向未知）
    /// 与旧数据为 `None`。墙网络（`wall_network`）与房间围合
    /// （`room_face`）以此建中心线图。
    #[serde(default)]
    pub endpoints: Option<((f64, f64), (f64, f64))>,
    /// 门窗规格编号（图块名解析，如 "M0921"/"C1515"/"FM1021"）；
    /// 无编号或旧数据为 `None`。
    #[serde(default)]
    pub spec_code: Option<String>,
    /// 规格洞口宽（mm，编号解析：M0921 → 900）；无编号为 `None`。
    #[serde(default)]
    pub spec_width_mm: Option<f64>,
    /// 规格洞口高（mm，编号解析：M0921 → 2100、C1515 → 1500）；
    /// 无编号为 `None`，扣洞口时按门 2.1m/窗 1.5m 默认高（见
    /// `wall_network`）。
    #[serde(default)]
    pub spec_height_mm: Option<f64>,
    /// 是否混凝土墙（beta.29）：仅 `kind == GeoKind::Wall` 时有
    /// 意义——混凝土墙候选 kind 仍为 Wall（墙网络/房间围合等
    /// 既有墙逻辑不漏），靠本标志与砌体墙区分计量。识别时按
    /// 来源图层分类预判（剪力墙/核心筒/SHEAR 等，见
    /// `classify_layer_category`）；图层指认确认后由
    /// `detect_geometry_candidates_assigned` 按用户指认回写。
    /// 合并墙段取长度加权多数。旧数据默认 false。
    /// beta.5 起与 `material_class.is_concrete()` 同步（识别后处理
    /// 统一回写；图层指认确认后同样同步）。
    #[serde(default)]
    pub is_concrete_wall: bool,
    /// 墙材质判定（beta.5，见 [`WallMaterialClass`]）：识别后处理
    /// 按图层/S-结构轮廓重合/墙厚+柱相连等证据判定；非墙候选与
    /// 旧数据为 `Unassigned`。界面分组/算量映射以此为准，
    /// `is_concrete_wall` 只作兼容标志。
    #[serde(default)]
    pub material_class: WallMaterialClass,
    /// 材质判定依据（beta.5，人读文案，如「建筑墙图层[…]·厚
    /// 200mm，无混凝土证据→砌体」「与S-结构参照墙轮廓重合
    /// 98%→混凝土剪力墙」）：段卡/列表/状态栏直接显示。
    /// 非墙候选与旧数据为空串。
    #[serde(default)]
    pub material_basis: String,
    /// 排除原因（beta.5）：`Some` 表示默认不勾选、不按墙算量
    /// （楼梯/看线/电梯井道等非墙图层、平面主体外孤立簇如
    /// 标高表/示意图线条、S-结构参照与建筑墙重叠防重复）。
    /// 候选保留供定位核对；用户图层指认确认后由
    /// `detect_geometry_candidates_assigned` 清除。置信度同时
    /// 封顶到默认勾选阈值以下。旧数据为 `None`。
    #[serde(default)]
    pub exclusion_reason: Option<String>,
}

impl Default for GeoCandidate {
    fn default() -> Self {
        Self {
            kind: GeoKind::Wall,
            confidence: 0.0,
            center: (0.0, 0.0),
            bounds: (0.0, 0.0, 0.0, 0.0),
            length_m: 0.0,
            area_m2: 0.0,
            width_m: 0.0,
            label: String::new(),
            layer: String::new(),
            block_instance: None,
            is_block_name_candidate: false,
            endpoints: None,
            spec_code: None,
            spec_width_mm: None,
            spec_height_mm: None,
            is_concrete_wall: false,
            material_class: WallMaterialClass::Unassigned,
            material_basis: String::new(),
            exclusion_reason: None,
        }
    }
}

impl GeoCandidate {
    pub fn with_block_instance(mut self, block_instance: Option<usize>) -> Self {
        self.block_instance = block_instance;
        self
    }
    pub(crate) fn as_block_name_candidate(mut self) -> Self {
        self.is_block_name_candidate = true;
        self
    }
    /// 设置轴线/洞口两端（图纸原始坐标）。
    pub fn with_endpoints(mut self, endpoints: Option<((f64, f64), (f64, f64))>) -> Self {
        self.endpoints = endpoints;
        self
    }
    /// 以米制坐标设置两端，内部换算回图纸原始坐标。
    pub(crate) fn with_endpoints_m(mut self, a: Pt, b: Pt, scale: f64) -> Self {
        self.endpoints = Some(((a.0 / scale, a.1 / scale), (b.0 / scale, b.1 / scale)));
        self
    }
    /// 设置门窗规格（编号 + 宽高 mm）。
    pub fn with_spec(
        mut self,
        spec_code: Option<String>,
        spec_width_mm: Option<f64>,
        spec_height_mm: Option<f64>,
    ) -> Self {
        self.spec_code = spec_code;
        self.spec_width_mm = spec_width_mm;
        self.spec_height_mm = spec_height_mm;
        self
    }
}

/// beta.30 B8 识别结果分组键+标题：类别+图层+尺寸（mm取整，
/// 墙厚按10mm档归并防碎组）。键带类别序号前缀，BTreeMap 排序即
/// 类别→图层→尺寸。beta.5 墙按材质分列：砌体/混凝土剪力墙/
/// 混凝土墙/待指认/已排除（带 exclusion_reason 者单列最后，
/// 旧数据无材质字段时按 is_concrete_wall 兼容归混凝土墙/墙体）。
pub fn geo_group_key_title(c: &GeoCandidate) -> (String, String) {
    let mm = |m: f64| (m * 1000.0).round() as i64;
    let wall_t = || ((mm(c.width_m) + 5) / 10) * 10;
    let (order, cat, size) = match c.kind {
        GeoKind::Wall if c.exclusion_reason.is_some() => (5, "已排除", format!("{}厚", wall_t())),
        GeoKind::Wall => {
            let t = wall_t();
            match c.material_class {
                WallMaterialClass::Masonry => (0, "砌体墙", format!("{t}厚")),
                WallMaterialClass::ShearWall => (1, "混凝土剪力墙", format!("{t}厚")),
                WallMaterialClass::ConcreteWall => (2, "混凝土墙", format!("{t}厚")),
                WallMaterialClass::Unassigned if c.is_concrete_wall => {
                    (2, "混凝土墙", format!("{t}厚"))
                }
                WallMaterialClass::Unassigned if c.material_basis.is_empty() => {
                    // 旧数据无判定依据：保持旧「墙体」组名
                    (0, "墙体", format!("{t}厚"))
                }
                WallMaterialClass::Unassigned => (3, "墙体（待指认）", format!("{t}厚")),
            }
        }
        GeoKind::Column => (
            6,
            "柱子",
            format!(
                "{}×{}",
                mm(c.length_m.max(c.width_m)),
                mm(c.length_m.min(c.width_m))
            ),
        ),
        GeoKind::Door => (
            7,
            "门",
            c.spec_code
                .clone()
                .unwrap_or_else(|| format!("宽{}", mm(c.length_m))),
        ),
        GeoKind::Window => (
            8,
            "窗",
            c.spec_code
                .clone()
                .unwrap_or_else(|| format!("宽{}", mm(c.length_m))),
        ),
    };
    (
        format!("{order}|{cat}|{}|{size}", c.layer),
        format!("{cat}·[{}]·{size}", c.layer),
    )
}

/// 画布拾取（beta.32）：在图纸原始坐标 `(wx, wy)` 附近
/// `max_dist`（同为图纸原始坐标单位，如 mm 图即 mm）内就近
/// 选一个候选，返回其在 `cands` 中的下标；无候选在范围内
/// （含空切片、`max_dist < 0` 或坐标非有限）返回 `None`。
/// `max_dist` 为含界（距离恰等于 `max_dist` 命中）。
///
/// 距离口径（与 `center`/`bounds`/`endpoints` 同坐标系）：
/// - 有 `endpoints`：点到中心线段的距离（投影钳制到段内，
///   退化为一点时即点距）——长墙点击其任意处都近，不被
///   中心距误导；墙候选再减半墙厚（beta.5：按墙体计距，
///   点在墙面双线上距离为 0，不被覆盖同点的柱/窗 bounds
///   抢走——真图砖墙面线点击曾被柱/窗候选抢拾。半墙厚由
///   bounds 短边推得，仅细长 bounds（长短比 ≥2）时适用，
///   斜墙 bounds 两边都大时不减、仍按中心线距）；
/// - 无 `endpoints`（柱/图块名候选/旧数据）：点到 `bounds`
///   矩形的距离（框内为 0，`bounds` 反转时先归一）；
///   `bounds` 退化为一点或非有限时改用点到 `center` 的距离。
///
/// 同距（容差取 `max_dist` 的 2% 与相对量级较大者，beta.5：
/// 真图坐标量级 ~9e6 时中心线距浮点误差已超旧 1e-9 容差，
/// 墙优先规则失效）时墙（`GeoKind::Wall`，含混凝土墙）
/// 优先于柱/门/窗——洞口与墙段重叠处点击先拾墙；仍同距
/// 则中心距近者优先，再同则下标小者优先，结果确定。
/// 明显更近的非墙候选仍胜过较远的墙。
pub fn nearest_geo_candidate(
    cands: &[GeoCandidate],
    wx: f64,
    wy: f64,
    max_dist: f64,
) -> Option<usize> {
    if !wx.is_finite() || !wy.is_finite() || !(max_dist >= 0.0) {
        return None;
    }
    // 点到线段距离（投影参数钳制 [0,1]）
    let seg_dist = |a: (f64, f64), b: (f64, f64)| -> f64 {
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let len2 = dx * dx + dy * dy;
        let t = if len2 > 0.0 {
            (((wx - a.0) * dx + (wy - a.1) * dy) / len2).clamp(0.0, 1.0)
        } else {
            0.0
        };
        (wx - (a.0 + t * dx)).hypot(wy - (a.1 + t * dy))
    };
    let cand_dist = |c: &GeoCandidate| -> f64 {
        if let Some((a, b)) = c.endpoints
            && a.0.is_finite()
            && a.1.is_finite()
            && b.0.is_finite()
            && b.1.is_finite()
        {
            let d = seg_dist(a, b);
            if c.kind == GeoKind::Wall {
                // 按墙体计距：投影落段内时减半墙厚（bounds
                // 短边/2，细长时）；段外延长方向不减（墙端面
                // 以中心线端点为界）
                let (dx, dy) = (b.0 - a.0, b.1 - a.1);
                let len2 = dx * dx + dy * dy;
                let t = if len2 > 0.0 {
                    ((wx - a.0) * dx + (wy - a.1) * dy) / len2
                } else {
                    0.0
                };
                let bw = (c.bounds.2 - c.bounds.0).abs();
                let bh = (c.bounds.3 - c.bounds.1).abs();
                let (short, long) = (bw.min(bh), bw.max(bh));
                if (0.0..=1.0).contains(&t)
                    && short.is_finite()
                    && short > 0.0
                    && long >= 2.0 * short
                {
                    return (d - short / 2.0).max(0.0);
                }
            }
            return d;
        }
        let (x0, y0, x1, y1) = c.bounds;
        if x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite() {
            let (min_x, max_x) = (x0.min(x1), x0.max(x1));
            let (min_y, max_y) = (y0.min(y1), y0.max(y1));
            if max_x > min_x || max_y > min_y {
                let dx = (min_x - wx).max(wx - max_x).max(0.0);
                let dy = (min_y - wy).max(wy - max_y).max(0.0);
                return dx.hypot(dy);
            }
        }
        (wx - c.center.0).hypot(wy - c.center.1)
    };

    // (下标, 距离, 中心距)
    let mut best: Option<(usize, f64, f64)> = None;
    for (i, c) in cands.iter().enumerate() {
        let d = cand_dist(c);
        if !d.is_finite() || d > max_dist {
            continue;
        }
        let center_d = (wx - c.center.0).hypot(wy - c.center.1);
        let center_d = if center_d.is_finite() {
            center_d
        } else {
            f64::INFINITY
        };
        let replace = match best {
            None => true,
            Some((bi, bd, bcd)) => {
                let tol = (max_dist * 0.02).max(1e-9 * bd.max(d).max(1.0));
                if d < bd - tol {
                    true
                } else if d > bd + tol {
                    false
                } else {
                    // 同距：墙优先，其次未排除者优先（beta.5：
                    // 建筑墙与 S-参照/楼梯等排除候选重叠时点取
                    // 必须定位到建筑墙，不得被排除候选抢拾），
                    // 再中心距，再下标（迭代序天然小者先）
                    let wall = c.kind == GeoKind::Wall;
                    let best_wall = cands[bi].kind == GeoKind::Wall;
                    let live = c.exclusion_reason.is_none();
                    let best_live = cands[bi].exclusion_reason.is_none();
                    (wall && !best_wall)
                        || (wall == best_wall && live && !best_live)
                        || (wall == best_wall && live == best_live && center_d < bcd - tol)
                }
            }
        };
        if replace {
            best = Some((i, d, center_d));
        }
    }
    best.map(|(i, _, _)| i)
}

/// 解析门窗规格编号：字母前缀（末字母 M=门 / C=窗，如 M、FM、C、TC；
/// MC/MLC 门连窗按门计，与 gcsp-core 门窗表口径一致）
/// + 2 位宽（分米）+ 2 位高（分米）。例：M0921 → ("M0921", 900, 2100)、
/// C1515 → ("C1515", 1500, 1500)、M1021 → 1000×2100、C0915 → 900×1500、
/// FM1021 → ("FM1021", 1000, 2100)。编号可嵌在块名中（如 "M0921乙"、
/// "A-M0921"、"FM-1021" 分隔符归一去掉），取首个可解析者；
/// "FM乙" 等无四位数字者返回 `None`（只取可解析者，不猜尺寸）。
/// 前缀超过 3 个字母或为 AM/PM/CM/MM 等非门窗缩写不认；
/// 宽 0.3–6.0m、高 0.3–4.5m 为合理洞口范围。
/// 返回 (规格编号, 宽 mm, 高 mm)。
pub fn parse_door_window_spec(name: &str) -> Option<(String, f64, f64)> {
    // 全角字母/数字归一为半角后大写扫描
    let up: Vec<char> = name
        .chars()
        .map(|c| match c {
            '\u{ff21}'..='\u{ff3a}' => char::from_u32(c as u32 - 0xfee0).unwrap_or(c),
            '\u{ff41}'..='\u{ff5a}' => char::from_u32(c as u32 - 0xfee0).unwrap_or(c),
            '\u{ff10}'..='\u{ff19}' => char::from_u32(c as u32 - 0xfee0).unwrap_or(c),
            _ => c,
        })
        .collect::<String>()
        .to_ascii_uppercase()
        .chars()
        .collect();
    let mut i = 0usize;
    while i < up.len() {
        if !up[i].is_ascii_alphabetic() {
            i += 1;
            continue;
        }
        // 字母前缀（连续字母段）
        let start = i;
        while i < up.len() && up[i].is_ascii_alphabetic() {
            i += 1;
        }
        let prefix: String = up[start..i].iter().collect();
        let prefix_ok = prefix.len() <= 3
            && !matches!(
                prefix.as_str(),
                "AM" | "PM" | "CM" | "MM" | "KM" | "AC" | "DC"
            )
            && (prefix.ends_with('M') || prefix.ends_with('C'));
        if !prefix_ok {
            continue;
        }
        // 前缀与数字间可有 -/_ 分隔符（FM-1021），编号归一去掉
        let mut d = i;
        if d < up.len() && (up[d] == '-' || up[d] == '_') {
            d += 1;
        }
        // 恰好 4 位数字（第 5 位不是数字，避免把长数字串误读为宽高）
        let digits: Vec<char> = up[d..].iter().take(4).copied().collect();
        let fifth_is_digit = up.get(d + 4).map(|c| c.is_ascii_digit()).unwrap_or(false);
        if digits.len() == 4 && digits.iter().all(|c| c.is_ascii_digit()) && !fifth_is_digit {
            let num = |a: char, b: char| {
                (a.to_digit(10).unwrap_or(0) * 10 + b.to_digit(10).unwrap_or(0)) as f64
            };
            let width_mm = num(digits[0], digits[1]) * 100.0;
            let height_mm = num(digits[2], digits[3]) * 100.0;
            if (300.0..=6000.0).contains(&width_mm) && (300.0..=4500.0).contains(&height_mm) {
                let code: String = prefix.chars().chain(digits).collect();
                return Some((code, width_mm, height_mm));
            }
        }
    }
    None
}

/// 一组图元/线段同属一个图块实例时返回该实例，否则 None。
fn same_block_instance(mut iter: impl Iterator<Item = Option<usize>>) -> Option<usize> {
    let first = iter.next()??;
    if iter.all(|i| i == Some(first)) {
        Some(first)
    } else {
        None
    }
}

/// 默认勾选阈值：候选置信度 ≥ 此值时界面默认勾选（app 侧反馈微调
/// 的基准值同为 0.60）。本模块的置信度标定以此为界：真墙（常用墙厚、
/// 长重叠）与柱图层上的柱在界上；家具/楼梯平行线、非常用墙厚、
/// 未知图层柱在界下，保留候选但默认不勾选。
pub const DEFAULT_CHECK_CONFIDENCE: f64 = 0.60;

/// 常用墙厚（米）：100/120/180/200/240/250/300/370mm。
pub(crate) const COMMON_WALL_THICKNESS_M: [f64; 8] =
    [0.100, 0.120, 0.180, 0.200, 0.240, 0.250, 0.300, 0.370];
/// 常用墙厚置信容差 ±15mm（绘图取整等小偏差可容忍；270/320mm
/// 距最近常用厚 20mm，置信上仍属非常用厚，不给加成）。
const WALL_THICKNESS_TOL_M: f64 = 0.015;
/// 墙厚分组归并容差 30mm：距最近常用厚 ≤30mm 归并该常用厚
/// （270→250、320→300，等距取较小者——量测厚常含粉刷层），
/// 远离常用厚保留原厚；两种情况标签均标「待核对」。
const WALL_THICKNESS_SNAP_TOL_MM: i64 = 30;
/// 单段墙长合理上限（米）：超过疑轴线/图框长线被误判，
/// 置信度封顶到默认勾选阈值以下，候选保留供人工核对。
pub const WALL_MAX_PLAUSIBLE_LENGTH_M: f64 = 60.0;
const WALL_LONG_SEGMENT_CONF_CAP: f64 = 0.55;

fn is_common_wall_thickness(thickness_m: f64) -> bool {
    COMMON_WALL_THICKNESS_M
        .iter()
        .any(|&t| (thickness_m - t).abs() <= WALL_THICKNESS_TOL_M)
}

/// 最近常用墙厚（mm）及距离：等距取较小者。
fn nearest_common_wall_thickness_mm(raw_mm: i64) -> (i64, i64) {
    let mut nearest = (COMMON_WALL_THICKNESS_M[0] * 1000.0).round() as i64;
    let mut nearest_diff = (raw_mm - nearest).abs();
    for &t in &COMMON_WALL_THICKNESS_M[1..] {
        let t_mm = (t * 1000.0).round() as i64;
        let diff = (raw_mm - t_mm).abs();
        if diff < nearest_diff {
            nearest = t_mm;
            nearest_diff = diff;
        }
    }
    (nearest, nearest_diff)
}

/// 墙厚归并：距最近常用厚 ≤30mm 时归并到该常用值（270→250、
/// 320→300、238→240），远离常用厚归整到厘米保留原厚
/// （如 335mm 保持 0.34）。墙网络按墙厚分组汇总用；归并/保留
/// 原厚的待核对说明见候选标签（[`annotate_wall_candidate`]）。
pub(crate) fn snap_wall_thickness_m(thickness_m: f64) -> f64 {
    if !thickness_m.is_finite() || thickness_m <= 0.0 {
        return 0.24;
    }
    let raw_mm = (thickness_m * 1000.0).round() as i64;
    let (nearest_mm, diff_mm) = nearest_common_wall_thickness_mm(raw_mm);
    if diff_mm <= WALL_THICKNESS_SNAP_TOL_MM {
        nearest_mm as f64 / 1000.0
    } else {
        (thickness_m * 100.0).round() / 100.0
    }
}

/// 墙候选合理性标注（幂等）：单段 >60m 封顶置信度不默认勾选并
/// 标疑轴线/图框长线；墙厚归并/远离常用厚标待核对。生成时与
/// 共线合并后各跑一遍（合并标签会重写，故合并后须再标注）。
fn annotate_wall_candidate(c: &mut GeoCandidate) {
    if c.kind != GeoKind::Wall {
        return;
    }
    if c.length_m > WALL_MAX_PLAUSIBLE_LENGTH_M {
        c.confidence = c.confidence.min(WALL_LONG_SEGMENT_CONF_CAP);
        if !c.label.contains("超长段") {
            c.label.push_str(&format!(
                "·超长段{:.1}m>60m疑轴线/图框长线，待核对不默认勾选",
                c.length_m
            ));
        }
    }
    if c.width_m.is_finite() && c.width_m > 0.0 {
        let raw_mm = (c.width_m * 1000.0).round() as i64;
        let (nearest_mm, diff_mm) = nearest_common_wall_thickness_mm(raw_mm);
        if diff_mm > 0 && diff_mm <= WALL_THICKNESS_SNAP_TOL_MM {
            if !c.label.contains("归并") {
                c.label
                    .push_str(&format!("·墙厚{raw_mm}mm归并{nearest_mm}mm待核对"));
            }
        } else if diff_mm > WALL_THICKNESS_SNAP_TOL_MM && !c.label.contains("非常用厚") {
            c.label
                .push_str(&format!("·墙厚{raw_mm}mm非常用厚保留原厚待核对"));
        }
    }
}

/// 图纸比例（图纸单位→米），异常时按 mm 图纸兜底 0.001，
/// 与旧工程文件默认值一致。
pub(crate) fn doc_scale(doc: &CadDocument) -> f64 {
    if doc.scale.is_finite() && doc.scale > 0.0 {
        doc.scale
    } else {
        0.001
    }
}

/// 墙厚置信度调整：常用墙厚 +0.12；容差外 −0.20——即使长重叠且
/// 图层吻合（+0.12），总置信度也压到默认勾选阈值以下（见墙配对
/// 公式），只保留候选供人工核对，不默认计量。
fn wall_thickness_adj(thickness_m: f64) -> f64 {
    wall_thickness_adj_on(thickness_m, false)
}

/// beta.18：双线/闭合环明确在墙图层（WALL/墙，含天正外部参照
/// 复合图层名如 `(2023)平面图05[新设-1]5[WALL]`）时，图层本身
/// 就是墙的证据，非常用墙厚（如 150/220/260/330mm 砌体/剪力墙）
/// 不再扣分压到默认勾选线下——真图纸验证发现这类墙候选全部
/// 默认未勾选，自动算量生成不出砌体 m³ 行。未知图层仍扣分。
fn wall_thickness_adj_on(thickness_m: f64, on_wall_layer: bool) -> f64 {
    if is_common_wall_thickness(thickness_m) {
        0.12
    } else if on_wall_layer {
        0.0
    } else {
        -0.20
    }
}

/// 明确非结构图层（家具/楼梯/洁具等）：`classify_layer_category`
/// 对这类图层返回 Other（无构件类别），故在此按关键词单独识别。
/// 这类图层上的平行线/矩形几何上再像墙/柱也不应默认计量：
/// 墙候选显著降置信度，柱候选直接不生成（柱图层关键词同时出现时
/// 以柱图层为准，见各调用处）。图层指认 UI 上线后应以用户指认为准。
pub(crate) fn is_nonstructural_layer(layer_name: &str) -> bool {
    const CN: &[&str] = &[
        "家具", "楼梯", "踏步", "台阶", "扶手", "栏杆", "洁具", "卫浴", "橱柜", "沙发", "床", "桌",
        "椅", "柜",
    ];
    if CN.iter().any(|k| layer_name.contains(k)) {
        return true;
    }
    let up = layer_name.to_ascii_uppercase();
    [
        "FURN", "STAIR", "STEP", "RAIL", "SANITARY", "KITCHEN", "SOFA", "BED", "TABLE", "CHAIR",
        "CABINET", "FIXTURE",
    ]
    .iter()
    .any(|k| up.contains(k))
}

/// beta.34 A6 结构参照图层：任一段（$0$ 分隔）以 S- / S_ 开头
/// （S-WALL、S-核心筒、参照$0$S-WALL、真图
/// `S-1#楼-…-2023$0$WALL`）。这类墙多为结构参照轮廓，与建筑
/// 墙重叠，默认不勾防重复计量，用户确认指认后以指认为准。
/// （beta.5 自 layer_assign 移入，口径不变。）
pub fn is_structural_reference_layer(layer: &str) -> bool {
    layer.split("$0$").any(|seg| {
        let up = seg.trim().to_ascii_uppercase();
        up.starts_with("S-") || up.starts_with("S_")
    })
}

/// beta.34 A6 可疑墙图层：电梯/看线等非墙图层名（EVTR、电梯、
/// 看线、井道、扶梯…）。已有明确墙层时这类墙候选默认不勾。
/// （beta.5 自 layer_assign 移入，口径不变。）
pub fn is_suspicious_wall_layer(layer: &str) -> bool {
    let seg = layer.rsplit("$0$").next().unwrap_or(layer);
    let up = seg.to_ascii_uppercase();
    ["EVTR", "ELEV", "LIFT", "ESCALATOR"]
        .iter()
        .any(|k| up.contains(k))
        || ["电梯", "看线", "井道", "扶梯", "楼梯井", "设备井", "管井"]
            .iter()
            .any(|k| seg.contains(k))
}

/// beta.5 非墙图层排除原因：楼梯/踏步/扶手/栏杆、电梯/看线/
/// 井道、防火分区界线、消火栓/设备等图层上的双线不是墙
/// （真图 STAIR 2 段、EVTR 7–16 段、看线、防火分区曾以
/// 高置信入墙候选）。返回排除原因文案；平面图内楼梯间墙
/// 通常画在 WALL 图层，不受影响。图层同时明确是墙类
/// （如「楼梯间墙」含墙字分类为 Wall）时不排除——墙名优先。
pub(crate) fn non_wall_layer_exclusion(layer: &str) -> Option<String> {
    if classify_layer_category(layer).is_wall() {
        return None;
    }
    let seg = layer.rsplit("$0$").next().unwrap_or(layer);
    let up = seg.to_ascii_uppercase();
    let stair = ["STAIR", "STEP", "RAIL"].iter().any(|k| up.contains(k))
        || ["楼梯", "踏步", "台阶", "扶手", "栏杆"]
            .iter()
            .any(|k| seg.contains(k));
    if stair {
        return Some(format!(
            "楼梯图层[{layer}]（踏步/扶手线，非楼梯间墙），默认排除不按墙算量"
        ));
    }
    if is_suspicious_wall_layer(layer) {
        return Some(format!(
            "可疑非墙图层[{layer}]（电梯/看线/井道线），默认排除不按墙算量；确为井道墙请图层指认确认"
        ));
    }
    if seg.contains("防火分区") || seg.contains("消火栓") || up.contains("EQUIP") {
        return Some(format!(
            "非墙图层[{layer}]（防火分区界线/设备线），默认排除不按墙算量"
        ));
    }
    None
}

/// 墙图层否决判柱：来源图层中有墙类（普通墙/混凝土墙，含
/// 剪力墙/砖墙）且无一柱图层时，矩形/长条/圆不判柱——剪力墙
/// 肢、砖墙垛与柱截面几何同形，图层是唯一区分证据；任一来源
/// 是柱图层时以柱图层为准（异形柱/构造柱可与墙线同图元组）。
fn wall_layer_vetoes_column(layers: &[&str]) -> bool {
    layers.iter().any(|l| classify_layer_category(l).is_wall())
        && !layers
            .iter()
            .any(|l| classify_layer_category(l) == ComponentCategory::Column)
}

/// 细长墙肢条：短边在墙厚范围（≤0.401m）、长 ≥0.6m、长宽比
/// ≥3。图层未知时也判墙不判柱（200mm 厚 800 长的矩形是墙肢，
/// 不是 800×200 的柱）；柱图层上不适用（异形柱以图层为准）。
fn is_elongated_wall_strip(long_m: f64, short_m: f64) -> bool {
    short_m > 0.0 && short_m <= 0.401 && long_m >= 0.6 && long_m / short_m >= 3.0
}

/// 墙图层上的长条矩形是否改判墙：长 ≥0.6m、短边（墙厚）
/// ≤0.6m（厚剪力墙可达 500–600mm）、长宽比 ≥1.5。方矩形
/// （如砖墙层 500×500）不改判墙，只抑制判柱，避免把墙垛
/// 冒充一段 500 厚墙进墙网络。
fn is_wall_layer_strip(long_m: f64, short_m: f64) -> bool {
    (0.08..=0.6).contains(&short_m) && long_m >= 0.6 && long_m / short_m >= 1.5
}

/// 置信度分组（界面分组展示/默认勾选策略用）：
/// 高 ≥0.8（可默认勾选）、中 ≥0.6（建议核对）、低 <0.6（逐条定位核对）。
pub fn confidence_band(conf: f64) -> &'static str {
    if conf >= 0.8 {
        "高"
    } else if conf >= 0.6 {
        "中"
    } else {
        "低"
    }
}

/// 候选合理性过滤（真实图纸常见误报抑制）：
/// - 置信度 <0.35 的噪声候选直接剔除（图层冲突压到下限的误判）；
/// - 柱/门/窗面积（area_m2 与 bounds 面积取大者）>1000m² 剔除
///   （多半是图框/场地边界被误判，或比例错误时的巨型环）；
/// - 墙长 >200m 剔除（单段墙不可能，多半是轴线/图框双线误判）；
///   60–200m 不剔除但置信封顶不默认勾选（见 `annotate_wall_candidate`）。
fn candidate_is_plausible(c: &GeoCandidate, scale: f64) -> bool {
    if !c.confidence.is_finite() || c.confidence < 0.35 {
        return false;
    }
    match c.kind {
        GeoKind::Wall => c.length_m.is_finite() && c.length_m <= 200.0,
        GeoKind::Column | GeoKind::Door | GeoKind::Window => {
            let bounds_area_m2 = ((c.bounds.2 - c.bounds.0).abs() * scale)
                * ((c.bounds.3 - c.bounds.1).abs() * scale);
            let area = c.area_m2.max(bounds_area_m2);
            area.is_finite() && area <= 1000.0
        }
    }
}

// ---------- 基础几何（内部一律米制） ----------

type Pt = (f64, f64);

fn sub(a: Pt, b: Pt) -> Pt {
    (a.0 - b.0, a.1 - b.1)
}
fn dot(a: Pt, b: Pt) -> f64 {
    a.0 * b.0 + a.1 * b.1
}
fn cross(a: Pt, b: Pt) -> f64 {
    a.0 * b.1 - a.1 * b.0
}
fn dist(a: Pt, b: Pt) -> f64 {
    let d = sub(a, b);
    dot(d, d).sqrt()
}
fn bounds_of(pts: &[Pt]) -> (f64, f64, f64, f64) {
    let mut b = (
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    );
    for &(x, y) in pts {
        b.0 = b.0.min(x);
        b.1 = b.1.min(y);
        b.2 = b.2.max(x);
        b.3 = b.3.max(y);
    }
    b
}
fn bounds_area(b: (f64, f64, f64, f64)) -> f64 {
    ((b.2 - b.0).max(0.0)) * ((b.3 - b.1).max(0.0))
}
fn bounds_iou(a: (f64, f64, f64, f64), b: (f64, f64, f64, f64)) -> f64 {
    let ix = (a.2.min(b.2) - a.0.max(b.0)).max(0.0);
    let iy = (a.3.min(b.3) - a.1.max(b.1)).max(0.0);
    let inter = ix * iy;
    let union = bounds_area(a) + bounds_area(b) - inter;
    if union <= 1e-12 {
        // 两者皆为退化 bounds（点/线）：完全重合视为 IoU=1
        if (a.0 - b.0).abs() < 1e-9
            && (a.1 - b.1).abs() < 1e-9
            && (a.2 - b.2).abs() < 1e-9
            && (a.3 - b.3).abs() < 1e-9
        {
            1.0
        } else {
            0.0
        }
    } else {
        inter / union
    }
}
fn polygon_area(pts: &[Pt]) -> f64 {
    let mut s = 0.0;
    for i in 0..pts.len() {
        let (x1, y1) = pts[i];
        let (x2, y2) = pts[(i + 1) % pts.len()];
        s += x1 * y2 - x2 * y1;
    }
    (s / 2.0).abs()
}

/// 轴线/图框图层：这类图层的长线不判墙（也不参与其他几何识别）。
/// 在 `classify_layer_category` 的轴线/标注类别之外补天正/常见
/// 命名：DOTE（天正轴线）、边框/图幅、BORDER、定位轴、中心线层。
fn is_axis_or_frame_layer(layer: &str) -> bool {
    const CN: &[&str] = &[
        "轴线",
        "轴网",
        "轴号",
        "定位轴",
        "图框",
        "边框",
        "图幅",
        "幅框",
    ];
    if CN.iter().any(|k| layer.contains(k)) {
        return true;
    }
    let up = layer.to_ascii_uppercase();
    [
        "AXIS",
        "GRID",
        "FRAME",
        "BORDER",
        "TITLEBLOCK",
        "DOTE",
        "CENTERLINE",
        "CENTRELINE",
    ]
    .iter()
    .any(|k| up.contains(k))
}

/// 图层是否排除在几何识别外：轴线/图框/标注类别或非可计量语义。
/// 这是唯一用到图层名做「排除」的地方，识别本身不看图层名。
fn layer_excluded(doc: &CadDocument, layer: &str) -> bool {
    if is_axis_or_frame_layer(layer)
        || matches!(
            classify_layer_category(layer),
            ComponentCategory::Axis | ComponentCategory::Annotation
        )
    {
        return true;
    }
    matches!(
        doc.layers.get(layer).map(|s| s.semantic),
        Some(LayerSemantic::NonQuantifiable)
    )
}

/// 图层类别与几何判读的吻合加成：吻合 +0.12，明确冲突 -0.06，
/// 未分类（Other）不变。多图层（双线分属两层）取最优者并以其为 layer。
/// 另两条评审步骤4规则在此统一生效：
/// - 任一来源图层是家具/楼梯等非结构图层且无图层吻合时 −0.35，
///   把这类平行线/矩形压到默认勾选阈值以下（候选保留供核对）；
/// - 柱候选无柱图层吻合时封顶 0.55：未知图层矩形与家具不可区分，
///   默认不勾选；柱图层上的柱经 +0.12 加成正常高置信。
/// 返回 (调整后置信度, 选定图层, 是否加成)。
fn apply_layer_boost(conf: f64, kind: GeoKind, layers: &[&str]) -> (f64, String, bool) {
    let mut best: Option<(f64, &str, bool)> = None;
    for &layer in layers {
        let cat = classify_layer_category(layer);
        let (adj, boosted) = match (kind, cat) {
            (GeoKind::Wall, ComponentCategory::Wall | ComponentCategory::ConcreteWall)
            | (GeoKind::Column, ComponentCategory::Column)
            | (GeoKind::Door | GeoKind::Window, ComponentCategory::DoorWindow) => (0.12, true),
            (_, ComponentCategory::Other) => (0.0, false),
            (_, ComponentCategory::Axis | ComponentCategory::Annotation) => (-0.10, false),
            _ => (-0.06, false),
        };
        let score = conf + adj;
        if best.map(|(b, _, _)| score > b).unwrap_or(true) {
            best = Some((score, layer, boosted));
        }
    }
    let (mut score, layer, boosted) = best.unwrap_or((conf, "", false));
    if !boosted && layers.iter().any(|l| is_nonstructural_layer(l)) {
        score -= 0.35;
    }
    if kind == GeoKind::Column && !boosted {
        score = score.min(0.55);
    }
    (score.clamp(0.30, 0.98), layer.to_string(), boosted)
}

#[allow(clippy::too_many_arguments)]
fn make_candidate(
    kind: GeoKind,
    conf: f64,
    center_m: Pt,
    bounds_m: (f64, f64, f64, f64),
    length_m: f64,
    width_m: f64,
    area_m2: f64,
    label: String,
    layers: &[&str],
    scale: f64,
) -> GeoCandidate {
    let (confidence, layer, boosted) = apply_layer_boost(conf, kind, layers);
    let label = if boosted {
        format!("{label}·图层吻合")
    } else {
        label
    };
    // 混凝土墙预判：墙候选且选定图层分类为混凝土墙（beta.29）
    let is_concrete_wall =
        kind == GeoKind::Wall && classify_layer_category(&layer) == ComponentCategory::ConcreteWall;
    let mut cand = GeoCandidate {
        kind,
        confidence,
        center: (center_m.0 / scale, center_m.1 / scale),
        bounds: (
            bounds_m.0 / scale,
            bounds_m.1 / scale,
            bounds_m.2 / scale,
            bounds_m.3 / scale,
        ),
        length_m,
        area_m2,
        width_m,
        label,
        layer,
        block_instance: None,
        is_block_name_candidate: false,
        endpoints: None,
        spec_code: None,
        spec_width_mm: None,
        spec_height_mm: None,
        is_concrete_wall,
        material_class: WallMaterialClass::Unassigned,
        material_basis: String::new(),
        exclusion_reason: None,
    };
    // 墙段长度/墙厚合理性：超长封顶不默认勾选、归并待核对
    annotate_wall_candidate(&mut cand);
    cand
}

/// 沿方向 dir（单位向量）以 center 为中点、长 length 的两端（米制）：
/// 矩形环墙中心线 / 闭合环墙与门窗洞口两端用。
fn axis_endpoints(center: Pt, dir: Pt, length: f64) -> (Pt, Pt) {
    (
        (
            center.0 - dir.0 * length / 2.0,
            center.1 - dir.1 * length / 2.0,
        ),
        (
            center.0 + dir.0 * length / 2.0,
            center.1 + dir.1 * length / 2.0,
        ),
    )
}

// ---------- 线段提取与平行线对 ----------

#[derive(Debug, Clone)]
struct Seg {
    a: Pt,
    b: Pt,
    layer: String,
    block_instance: Option<usize>,
    len: f64,
    dir: Pt, // 单位向量（方向任意）
    mid: Pt,
}

fn extract_segments(doc: &CadDocument, scale: f64) -> Vec<Seg> {
    let mut raw: Vec<(Pt, Pt, String, Option<usize>)> = Vec::new();
    for prim in &doc.primitives {
        match prim {
            CadPrimitive::Line {
                layer,
                x1,
                y1,
                x2,
                y2,
                ..
            } => {
                if !layer_excluded(doc, layer) {
                    raw.push((
                        (*x1 * scale, *y1 * scale),
                        (*x2 * scale, *y2 * scale),
                        layer.clone(),
                        prim.block_instance(),
                    ));
                }
            }
            CadPrimitive::Polyline {
                layer, pts, closed, ..
            } => {
                if layer_excluded(doc, layer) || pts.len() < 2 {
                    continue;
                }
                let m: Vec<Pt> = pts.iter().map(|&(x, y)| (x * scale, y * scale)).collect();
                for w in m.windows(2) {
                    raw.push((w[0], w[1], layer.clone(), prim.block_instance()));
                }
                if *closed {
                    raw.push((
                        *m.last().unwrap(),
                        m[0],
                        layer.clone(),
                        prim.block_instance(),
                    ));
                }
            }
            _ => {}
        }
    }
    // 去掉零长/非有限线段，并对完全重合的重复线段去重（图纸里很常见）；
    // 重复时优先保留图层已明确分类的那条，便于置信度加成。
    let mut segs: Vec<Seg> = Vec::new();
    let mut index: HashMap<(i64, i64, i64, i64), usize> = HashMap::new();
    for (a, b, layer, block_instance) in raw {
        if !a.0.is_finite() || !a.1.is_finite() || !b.0.is_finite() || !b.1.is_finite() {
            continue;
        }
        let len = dist(a, b);
        if len < 0.03 {
            continue;
        }
        let qa = ((a.0 * 1000.0).round() as i64, (a.1 * 1000.0).round() as i64);
        let qb = ((b.0 * 1000.0).round() as i64, (b.1 * 1000.0).round() as i64);
        let key = if qa <= qb {
            (qa.0, qa.1, qb.0, qb.1)
        } else {
            (qb.0, qb.1, qa.0, qa.1)
        };
        if let Some(&i) = index.get(&key) {
            if classify_layer_category(&segs[i].layer) == ComponentCategory::Other
                && classify_layer_category(&layer) != ComponentCategory::Other
            {
                segs[i].layer = layer;
                segs[i].block_instance = block_instance;
            }
            continue;
        }
        let d = sub(b, a);
        index.insert(key, segs.len());
        segs.push(Seg {
            a,
            b,
            layer,
            block_instance,
            len,
            dir: (d.0 / len, d.1 / len),
            mid: ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0),
        });
    }
    segs
}

/// 一对平行线段的几何关系（投影坐标 t 沿 dir，法向坐标 c 沿 normal）。
#[derive(Debug, Clone)]
struct PairInfo {
    i: usize,
    j: usize,
    spacing: f64,
    overlap: f64,
    t0: f64, // 重叠区间
    t1: f64,
    dir: Pt,
    normal: Pt,
    c_i: f64,
    c_j: f64,
    start_i: f64,
    end_i: f64,
    start_j: f64,
    end_j: f64,
}

fn pair_info(segs: &[Seg], i: usize, j: usize) -> Option<PairInfo> {
    let (si, sj) = (&segs[i], &segs[j]);
    // 平行：夹角 ≤ 约 2°
    if cross(si.dir, sj.dir).abs() > 0.035 || dot(si.dir, sj.dir).abs() < 0.999 {
        return None;
    }
    let dir_j = if dot(si.dir, sj.dir) < 0.0 {
        (-sj.dir.0, -sj.dir.1)
    } else {
        sj.dir
    };
    let mut dir = (si.dir.0 + dir_j.0, si.dir.1 + dir_j.1);
    let dl = dot(dir, dir).sqrt();
    if dl < 1e-9 {
        return None;
    }
    dir = (dir.0 / dl, dir.1 / dl);
    let normal = (-dir.1, dir.0);
    // 间距：j 两端点到 i 所在直线的有向距离，要求同侧且接近（真平行）
    let d1 = cross(si.dir, sub(sj.a, si.a));
    let d2 = cross(si.dir, sub(sj.b, si.a));
    if d1 * d2 < 0.0 && d1.abs().min(d2.abs()) > 0.02 {
        return None; // 两线相交
    }
    if (d1 - d2).abs() > 0.08 {
        return None;
    }
    let spacing = ((d1 + d2) / 2.0).abs();
    if !(0.02..=1.5).contains(&spacing) {
        return None;
    }
    let interval = |s: &Seg| {
        let (ta, tb) = (dot(s.a, dir), dot(s.b, dir));
        (ta.min(tb), ta.max(tb))
    };
    let (start_i, end_i) = interval(si);
    let (start_j, end_j) = interval(sj);
    let t0 = start_i.max(start_j);
    let t1 = end_i.min(end_j);
    let overlap = t1 - t0;
    if overlap <= 0.05 {
        return None;
    }
    Some(PairInfo {
        i,
        j,
        spacing,
        overlap,
        t0,
        t1,
        dir,
        normal,
        c_i: dot(si.mid, normal),
        c_j: dot(sj.mid, normal),
        start_i,
        end_i,
        start_j,
        end_j,
    })
}

/// 枚举全部平行线对。按方向角分桶（2°/桶，查相邻桶），桶内按法向偏移
/// 排序后滑动窗口（偏移差 ≤1.6m），避免 O(n²) 全配对。
fn parallel_pairs(segs: &[Seg]) -> Vec<PairInfo> {
    const BINS: usize = 90;
    let bin_width = std::f64::consts::PI / BINS as f64;
    let mut bins: Vec<Vec<usize>> = vec![Vec::new(); BINS];
    for (idx, s) in segs.iter().enumerate() {
        let ang = s.dir.1.atan2(s.dir.0).rem_euclid(std::f64::consts::PI);
        let b = ((ang / bin_width) as usize).min(BINS - 1);
        bins[b].push(idx);
    }
    let mut seen: HashSet<(usize, usize)> = HashSet::new();
    let mut pairs = Vec::new();
    for b in 0..BINS {
        let mut members: Vec<usize> = Vec::new();
        for db in [BINS - 1, 0, 1] {
            members.extend_from_slice(&bins[(b + db) % BINS]);
        }
        if members.len() < 2 {
            continue;
        }
        let mid_ang = (b as f64 + 0.5) * bin_width;
        let n_ref = (-mid_ang.sin(), mid_ang.cos());
        let dir_ref = (mid_ang.cos(), mid_ang.sin());
        // beta.26 空间预过滤：沿轴区间不重叠的线对不可能配对（多幅
        // 平面并排时同法向坐标线段极多，旧版逐对 pair_info 全图
        // 3.5s）；区间预计算后内层只做两次比较。
        let mut items: Vec<(f64, usize, f64, f64)> = members
            .iter()
            .map(|&i| {
                let (ta, tb) = (dot(segs[i].a, dir_ref), dot(segs[i].b, dir_ref));
                (dot(segs[i].mid, n_ref), i, ta.min(tb), ta.max(tb))
            })
            .collect();
        items.sort_by(|x, y| x.0.partial_cmp(&y.0).unwrap_or(std::cmp::Ordering::Equal));
        for left in 0..items.len() {
            for right in (left + 1)..items.len() {
                if items[right].0 - items[left].0 > 1.6 {
                    break;
                }
                // 沿轴重叠须 >0.05m（pair_info 同口径，留 0.1 余量
                // 容方向角偏差），否则跳过且不进 seen 哈希
                if items[left].3.min(items[right].3) - items[left].2.max(items[right].2) <= -0.1 {
                    continue;
                }
                let (i, j) = if items[left].1 < items[right].1 {
                    (items[left].1, items[right].1)
                } else {
                    (items[right].1, items[left].1)
                };
                if i == j || !seen.insert((i, j)) {
                    continue;
                }
                if let Some(p) = pair_info(segs, i, j) {
                    pairs.push(p);
                }
            }
        }
    }
    pairs
}

impl PairInfo {
    /// 重叠段中点（双线中心线中点）与四角 bounds（米制）
    fn center_and_bounds(&self) -> (Pt, (f64, f64, f64, f64)) {
        let pt = |t: f64, c: f64| {
            (
                self.dir.0 * t + self.normal.0 * c,
                self.dir.1 * t + self.normal.1 * c,
            )
        };
        let center = pt((self.t0 + self.t1) / 2.0, (self.c_i + self.c_j) / 2.0);
        let corners = [
            pt(self.t0, self.c_i),
            pt(self.t0, self.c_j),
            pt(self.t1, self.c_i),
            pt(self.t1, self.c_j),
        ];
        (center, bounds_of(&corners))
    }
    /// 重叠段中心线两端（米制）：墙中心线端点 / 双线窗洞口两端。
    fn centerline_endpoints(&self) -> (Pt, Pt) {
        let c_mid = (self.c_i + self.c_j) / 2.0;
        let pt = |t: f64| {
            (
                self.dir.0 * t + self.normal.0 * c_mid,
                self.dir.1 * t + self.normal.1 * c_mid,
            )
        };
        (pt(self.t0), pt(self.t1))
    }
    fn alignment(&self) -> f64 {
        (self.start_i - self.start_j)
            .abs()
            .max((self.end_i - self.end_j).abs())
    }
}

// ---------- 各类识别 ----------

/// 窗：≥3 条平行短线组成的簇。返回候选及簇内线对集合（这些线对不再判墙）。
fn detect_windows(
    segs: &[Seg],
    pairs: &[PairInfo],
    scale: f64,
) -> (Vec<GeoCandidate>, HashSet<(usize, usize)>) {
    // 建图：相邻平行短线（间距 0.025–0.25、重叠 ≥85% 短线、端部对齐 ≤0.2m）
    let mut adj: HashMap<usize, Vec<usize>> = HashMap::new();
    for p in pairs {
        let (si, sj) = (&segs[p.i], &segs[p.j]);
        if !(0.5..=3.2).contains(&si.len) || !(0.5..=3.2).contains(&sj.len) {
            continue;
        }
        if !(0.025..=0.25).contains(&p.spacing)
            || p.overlap < 0.85 * si.len.min(sj.len)
            || p.alignment() > 0.20
        {
            continue;
        }
        adj.entry(p.i).or_default().push(p.j);
        adj.entry(p.j).or_default().push(p.i);
    }
    let mut visited: HashSet<usize> = HashSet::new();
    let mut out = Vec::new();
    let mut window_pairs: HashSet<(usize, usize)> = HashSet::new();
    let nodes: Vec<usize> = adj.keys().copied().collect();
    for start in nodes {
        if !visited.insert(start) {
            continue;
        }
        // 连通分量
        let mut comp = vec![start];
        let mut stack = vec![start];
        while let Some(n) = stack.pop() {
            for &m in adj.get(&n).into_iter().flatten() {
                if visited.insert(m) {
                    comp.push(m);
                    stack.push(m);
                }
            }
        }
        if comp.len() < 3 {
            continue;
        }
        // 簇平均方向与各线法向偏移
        let ref_dir = segs[comp[0]].dir;
        let mut dir = (0.0, 0.0);
        for &i in &comp {
            let d = segs[i].dir;
            let d = if dot(d, ref_dir) < 0.0 {
                (-d.0, -d.1)
            } else {
                d
            };
            dir.0 += d.0;
            dir.1 += d.1;
        }
        let dl = dot(dir, dir).sqrt();
        if dl < 1e-9 {
            continue;
        }
        dir = (dir.0 / dl, dir.1 / dl);
        let normal = (-dir.1, dir.0);
        let mut offsets: Vec<f64> = comp.iter().map(|&i| dot(segs[i].mid, normal)).collect();
        offsets.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        // 不同偏移层数（间隔 >0.025 视为新的一条线）
        let mut distinct = 1usize;
        for w in offsets.windows(2) {
            if w[1] - w[0] > 0.025 {
                distinct += 1;
            }
        }
        let span = offsets[offsets.len() - 1] - offsets[0];
        if distinct < 3 || !(0.06..=0.45).contains(&span) {
            continue;
        }
        let (mut t_start_max, mut t_end_min) = (f64::NEG_INFINITY, f64::INFINITY);
        let (mut t_min, mut t_max) = (f64::INFINITY, f64::NEG_INFINITY);
        let mut lens: Vec<f64> = Vec::new();
        for &i in &comp {
            let (ta, tb) = (dot(segs[i].a, dir), dot(segs[i].b, dir));
            let (s, e) = (ta.min(tb), ta.max(tb));
            t_start_max = t_start_max.max(s);
            t_end_min = t_end_min.min(e);
            t_min = t_min.min(s);
            t_max = t_max.max(e);
            lens.push(segs[i].len);
        }
        if t_end_min - t_start_max < 0.5 {
            continue; // 公共重叠太短
        }
        lens.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let length = lens[lens.len() / 2];
        let pt = |t: f64, c: f64| (dir.0 * t + normal.0 * c, dir.1 * t + normal.1 * c);
        let c_mid = (offsets[0] + offsets[offsets.len() - 1]) / 2.0;
        let center = pt((t_start_max + t_end_min) / 2.0, c_mid);
        let corners = [
            pt(t_min, offsets[0]),
            pt(t_min, offsets[offsets.len() - 1]),
            pt(t_max, offsets[0]),
            pt(t_max, offsets[offsets.len() - 1]),
        ];
        let layers: Vec<&str> = comp.iter().map(|&i| segs[i].layer.as_str()).collect();
        let conf = 0.72 + 0.04 * (distinct - 3).min(3) as f64;
        out.push(
            make_candidate(
                GeoKind::Window,
                conf,
                center,
                bounds_of(&corners),
                length,
                span,
                length * span,
                format!("窗·平行短线×{distinct} 宽{length:.2}m"),
                &layers,
                scale,
            )
            // 洞口两端：平行线中心线两端（以窗宽 length 为准，
            // 与 length_m 一致，供墙网络挂载/扣洞口）
            .with_endpoints_m(
                (
                    center.0 - dir.0 * length / 2.0,
                    center.1 - dir.1 * length / 2.0,
                ),
                (
                    center.0 + dir.0 * length / 2.0,
                    center.1 + dir.1 * length / 2.0,
                ),
                scale,
            )
            .with_block_instance(same_block_instance(
                comp.iter().map(|&i| segs[i].block_instance),
            )),
        );
        for a in 0..comp.len() {
            for b in (a + 1)..comp.len() {
                let (i, j) = if comp[a] < comp[b] {
                    (comp[a], comp[b])
                } else {
                    (comp[b], comp[a])
                };
                window_pairs.insert((i, j));
            }
        }
    }
    (out, window_pairs)
}

/// 方向向量符号规范化（首个非零分量为正），使同一线段在不同线对中
/// 的投影坐标可比（占用区间比较用）。
fn canonical_dir(dir: Pt) -> Pt {
    if dir.0 < -1e-9 || (dir.0.abs() <= 1e-9 && dir.1 < 0.0) {
        (-dir.0, -dir.1)
    } else {
        dir
    }
}

/// 墙（平行双线）与门窗图层上的双线窗。`skip_pairs` 为已判窗簇内的线对。
///
/// 评审步骤4配对规则：
/// - 两线之间还有别的平行线（法向位置严格居中、与重叠区间重叠
///   ≥0.6m 且 ≥ 重叠长 50%；窗簇线与门窗图层线不算阻断线）时，
///   外侧对不配对——它不是一面墙的两个面；
/// - ≥3 条等距平行线（相邻间距差 ≤40mm、逐对重叠达墙标准）判
///   楼梯踏步/填充，相邻对也不判墙；双线同属墙图层时豁免（两面
///   平行真墙净距恰等于墙厚等情形以图层为准）；
/// - 候选按置信度（配对质量）贪心接受，同一线段的同一区间只能被
///   一个候选占用（区间重叠 >50mm 即冲突），不重叠区间可复用
///   （长墙线被洞口打断成多段对侧线时仍可逐段配对）；
/// - 置信度 = 0.38 + 0.18×重叠比 + 0.10×min(重叠长/3m,1)
///   + 墙厚调整（常用 ±15mm 内 +0.12，容差外 −0.20），再经图层
///   加成/非结构图层扣分。真墙（常用墙厚、长重叠）≥0.78，家具/
///   楼梯图层平行线与非常用墙厚均 <0.60 默认不勾选。
fn detect_walls_and_pair_windows(
    segs: &[Seg],
    pairs: &[PairInfo],
    skip_pairs: &HashSet<(usize, usize)>,
    scale: f64,
) -> Vec<GeoCandidate> {
    // 窗簇成员线：不作为墙配对的阻断线（窗线本就在墙厚范围内）
    let window_segs: HashSet<usize> = skip_pairs.iter().flat_map(|&(i, j)| [i, j]).collect();
    // 线段 -> 涉及它的线对下标（阻断线/等距邻居查询用，避免全表扫描）
    let mut adj: HashMap<usize, Vec<usize>> = HashMap::new();
    for (idx, p) in pairs.iter().enumerate() {
        adj.entry(p.i).or_default().push(idx);
        adj.entry(p.j).or_default().push(idx);
    }
    // 等距邻居：间距在墙厚范围、重叠达墙标准的线对，记录带符号法向偏移
    // （方向规范化后偏移符号与线对方向无关）
    let mut neighbors: HashMap<usize, Vec<(usize, f64)>> = HashMap::new();
    for p in pairs {
        if skip_pairs.contains(&(p.i, p.j)) {
            continue;
        }
        let min_len = segs[p.i].len.min(segs[p.j].len);
        if !(0.099..=0.401).contains(&p.spacing) || p.overlap < 0.6 || p.overlap < 0.5 * min_len {
            continue;
        }
        let dir = canonical_dir(p.dir);
        let normal = (-dir.1, dir.0);
        let offset = dot(sub(segs[p.j].mid, segs[p.i].mid), normal);
        neighbors.entry(p.i).or_default().push((p.j, offset));
        neighbors.entry(p.j).or_default().push((p.i, -offset));
    }
    // 等距线组长度：沿候选对的步距向两侧逐级走（每步间距差 ≤40mm）
    let equidistant_run_len = |p: &PairInfo| -> usize {
        let dir = canonical_dir(p.dir);
        let normal = (-dir.1, dir.0);
        let step = dot(sub(segs[p.j].mid, segs[p.i].mid), normal);
        let walk = |from: usize, want: f64| -> usize {
            let mut count = 0;
            let mut cur = from;
            let mut seen: HashSet<usize> = HashSet::from([p.i, p.j]);
            loop {
                let next = neighbors
                    .get(&cur)
                    .into_iter()
                    .flatten()
                    .find(|&&(n, off)| !seen.contains(&n) && (off - want).abs() <= 0.04);
                match next {
                    Some(&(n, _)) => {
                        seen.insert(n);
                        cur = n;
                        count += 1;
                    }
                    None => return count,
                }
            }
        };
        2 + walk(p.j, step) + walk(p.i, -step)
    };
    // 两线之间是否有阻断平行线（见函数头规则）
    let has_between_line = |p: &PairInfo| -> bool {
        let (c_lo, c_hi) = (p.c_i.min(p.c_j), p.c_i.max(p.c_j));
        adj.get(&p.i).into_iter().flatten().any(|&idx| {
            let q = &pairs[idx];
            let k = if q.i == p.i { q.j } else { q.i };
            if k == p.j || window_segs.contains(&k) {
                return false;
            }
            if classify_layer_category(&segs[k].layer) == ComponentCategory::DoorWindow {
                return false;
            }
            let c = dot(segs[k].mid, p.normal);
            if c <= c_lo + 0.02 || c >= c_hi - 0.02 {
                return false;
            }
            let (ta, tb) = (dot(segs[k].a, p.dir), dot(segs[k].b, p.dir));
            let overlap = ta.max(tb).min(p.t1) - ta.min(tb).max(p.t0);
            overlap >= 0.6 && overlap >= 0.5 * p.overlap
        })
    };

    struct Entry {
        cand: GeoCandidate,
        i: usize,
        j: usize,
        interval_i: (f64, f64),
        interval_j: (f64, f64),
        overlap: f64,
    }
    // 候选重叠段在各线段自身规范化方向上的投影区间（占用比较用）
    let seg_interval = |p: &PairInfo, seg: usize, c: f64| -> (f64, f64) {
        let dir = canonical_dir(segs[seg].dir);
        let pt = |t: f64| (p.dir.0 * t + p.normal.0 * c, p.dir.1 * t + p.normal.1 * c);
        let (s0, s1) = (dot(pt(p.t0), dir), dot(pt(p.t1), dir));
        (s0.min(s1), s0.max(s1))
    };

    let mut entries: Vec<Entry> = Vec::new();
    for p in pairs {
        if skip_pairs.contains(&(p.i, p.j)) {
            continue;
        }
        let (si, sj) = (&segs[p.i], &segs[p.j]);
        let min_len = si.len.min(sj.len);
        let layers = [si.layer.as_str(), sj.layer.as_str()];
        let on_door_window_layer = layers
            .iter()
            .any(|l| classify_layer_category(l) == ComponentCategory::DoorWindow);
        // 门窗图层上的平行双短线：判窗不判墙
        if on_door_window_layer
            && (0.08..=0.40).contains(&p.spacing)
            && (0.6..=3.0).contains(&si.len)
            && (0.6..=3.0).contains(&sj.len)
            && p.overlap >= 0.85 * min_len
            && p.alignment() <= 0.15
        {
            let (center, bounds) = p.center_and_bounds();
            entries.push(Entry {
                cand: make_candidate(
                    GeoKind::Window,
                    0.68,
                    center,
                    bounds,
                    p.overlap,
                    p.spacing,
                    p.overlap * p.spacing,
                    format!("窗·平行双线 宽{:.2}m", p.overlap),
                    &layers,
                    scale,
                )
                .with_endpoints_m(
                    p.centerline_endpoints().0,
                    p.centerline_endpoints().1,
                    scale,
                )
                .with_block_instance(same_block_instance(
                    [si.block_instance, sj.block_instance].into_iter(),
                )),
                i: p.i,
                j: p.j,
                interval_i: seg_interval(p, p.i, p.c_i),
                interval_j: seg_interval(p, p.j, p.c_j),
                overlap: p.overlap,
            });
            continue;
        }
        // 墙：间距 0.099–0.401m（名义 100–400mm 墙厚含 1mm 容差，
        // 如 3950/4050mm 双线换算间距 0.099999…m 不得漏判），重叠 ≥0.6m 且 ≥ 短线长 50%；
        // beta.18 双线同在墙图层时放宽到重叠 ≥0.4m 且 ≥ 短线长 40%
        // （天正墙轮廓在转角/洞口处被打断成碎段，严格阈值漏墙）
        let both_on_wall_layer = layers.iter().all(|l| classify_layer_category(l).is_wall());
        let (min_overlap, min_ratio) = if both_on_wall_layer {
            (0.4, 0.4)
        } else {
            (0.6, 0.5)
        };
        if !(0.099..=0.401).contains(&p.spacing)
            || p.overlap < min_overlap
            || p.overlap < min_ratio * min_len
        {
            continue;
        }
        if has_between_line(p) {
            continue;
        }
        if !both_on_wall_layer && equidistant_run_len(p) >= 3 {
            continue; // 等距平行线组：楼梯踏步/填充，不判墙
        }
        let (center, bounds) = p.center_and_bounds();
        let overlap_ratio = (p.overlap / min_len).min(1.0);
        let conf = 0.38
            + 0.18 * overlap_ratio
            + 0.10 * (p.overlap / 3.0).min(1.0)
            + wall_thickness_adj_on(p.spacing, both_on_wall_layer);
        entries.push(Entry {
            cand: make_candidate(
                GeoKind::Wall,
                conf,
                center,
                bounds,
                p.overlap,
                p.spacing,
                p.overlap * p.spacing,
                format!(
                    "墙体·平行双线 长{:.2}m 厚{:.0}mm",
                    p.overlap,
                    p.spacing * 1000.0
                ),
                &layers,
                scale,
            )
            // 墙中心线两端（重叠段中心线）
            .with_endpoints_m(
                p.centerline_endpoints().0,
                p.centerline_endpoints().1,
                scale,
            )
            .with_block_instance(same_block_instance(
                [si.block_instance, sj.block_instance].into_iter(),
            )),
            i: p.i,
            j: p.j,
            interval_i: seg_interval(p, p.i, p.c_i),
            interval_j: seg_interval(p, p.j, p.c_j),
            overlap: p.overlap,
        });
    }

    // 贪心占用：按置信度（配对质量）降序、重叠长降序接受；
    // 同一线段区间被占用后，后续候选不得再用该区间（重叠 >50mm 冲突）
    entries.sort_by(|a, b| {
        b.cand
            .confidence
            .partial_cmp(&a.cand.confidence)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(
                b.overlap
                    .partial_cmp(&a.overlap)
                    .unwrap_or(std::cmp::Ordering::Equal),
            )
    });
    let mut occupied: HashMap<usize, Vec<(f64, f64)>> = HashMap::new();
    let mut out = Vec::new();
    for e in entries {
        let conflict = [(e.i, e.interval_i), (e.j, e.interval_j)]
            .iter()
            .any(|(seg, iv)| {
                occupied
                    .get(seg)
                    .into_iter()
                    .flatten()
                    .any(|&(s, t)| iv.1.min(t) - iv.0.max(s) > 0.05)
            });
        if conflict {
            continue;
        }
        occupied.entry(e.i).or_default().push(e.interval_i);
        occupied.entry(e.j).or_default().push(e.interval_j);
        out.push(e.cand);
    }
    out
}

/// 端点空间索引：查某点附近的线段端点（门扇连接、矩形柱封口用）。
struct EndpointIndex<'a> {
    segs: &'a [Seg],
    cells: HashMap<(i64, i64), Vec<usize>>,
}
impl<'a> EndpointIndex<'a> {
    fn new(segs: &'a [Seg]) -> Self {
        let mut cells: HashMap<(i64, i64), Vec<usize>> = HashMap::new();
        for (i, s) in segs.iter().enumerate() {
            for p in [s.a, s.b] {
                cells
                    .entry(((p.0 / 0.1).floor() as i64, (p.1 / 0.1).floor() as i64))
                    .or_default()
                    .push(i);
            }
        }
        Self { segs, cells }
    }
    /// 有端点落在 p 的 tol 半径内的线段下标（去重）
    fn segs_near(&self, p: Pt, tol: f64) -> Vec<usize> {
        let (cx, cy) = ((p.0 / 0.1).floor() as i64, (p.1 / 0.1).floor() as i64);
        let r = (tol / 0.1).ceil() as i64;
        let mut out = Vec::new();
        for dx in -r..=r {
            for dy in -r..=r {
                for &i in self.cells.get(&(cx + dx, cy + dy)).into_iter().flatten() {
                    let s = &self.segs[i];
                    if (dist(s.a, p) <= tol || dist(s.b, p) <= tol) && !out.contains(&i) {
                        out.push(i);
                    }
                }
            }
        }
        out
    }
    /// 是否存在一条线段（排除 excl）恰好连接 p、q 两点（容差 tol）
    fn has_connector(&self, p: Pt, q: Pt, excl: (usize, usize), tol: f64) -> bool {
        self.segs_near(p, tol).into_iter().any(|i| {
            if i == excl.0 || i == excl.1 {
                return false;
            }
            let s = &self.segs[i];
            (dist(s.a, p) <= tol && dist(s.b, q) <= tol)
                || (dist(s.b, p) <= tol && dist(s.a, q) <= tol)
        })
    }
}

/// 柱：四条直线围成的矩形（对边平行等长对齐 + 两端有封口线段）。
/// 墙图层（剪力墙/砖墙等、无柱图层）上的矩形不判柱：长条改判
/// 墙（与平行双线墙候选同位置，由合并/去重收敛为一条），
/// 方矩形直接抑制；细长墙肢条图层未知时也不判柱，交双线判墙。
fn detect_columns_from_lines(
    segs: &[Seg],
    pairs: &[PairInfo],
    endpoints: &EndpointIndex,
    scale: f64,
) -> Vec<GeoCandidate> {
    let mut out = Vec::new();
    for p in pairs {
        let (si, sj) = (&segs[p.i], &segs[p.j]);
        if !(0.2..=1.5).contains(&p.spacing)
            || !(0.2..=1.5).contains(&si.len)
            || !(0.2..=1.5).contains(&sj.len)
            || (si.len - sj.len).abs() > 0.06
            || p.alignment() > 0.06
        {
            continue;
        }
        let avg_len = (si.len + sj.len) / 2.0;
        let (long, short) = (avg_len.max(p.spacing), avg_len.min(p.spacing));
        let layers = [si.layer.as_str(), sj.layer.as_str()];
        let on_column_layer = layers
            .iter()
            .any(|l| classify_layer_category(l) == ComponentCategory::Column);
        // 家具/楼梯等非结构图层上的矩形（如 1.2×0.6 桌子）不判柱
        if !on_column_layer && layers.iter().any(|l| is_nonstructural_layer(l)) {
            continue;
        }
        // 墙图层矩形不判柱（剪力墙肢/砖墙垛与柱同形，以图层为准）
        let wall_veto = wall_layer_vetoes_column(&layers);
        if wall_veto && !is_wall_layer_strip(long, short) {
            continue; // 方矩形：只抑制，不另报墙
        }
        // 细长墙肢条（短边≤0.401、长≥0.6、长宽比≥3）交给双线判墙；
        // 墙图层长条已在上面放行到改判墙分支，不在此拦截
        if !on_column_layer && !wall_veto && is_elongated_wall_strip(long, short) {
            continue;
        }
        // 两端封口：对应端点之间须有连接线段
        let ends = |s: &Seg| {
            if dot(s.a, p.dir) <= dot(s.b, p.dir) {
                (s.a, s.b)
            } else {
                (s.b, s.a)
            }
        };
        let (i_lo, i_hi) = ends(si);
        let (j_lo, j_hi) = ends(sj);
        if !endpoints.has_connector(i_lo, j_lo, (p.i, p.j), 0.06)
            || !endpoints.has_connector(i_hi, j_hi, (p.i, p.j), 0.06)
        {
            continue;
        }
        let corners = [i_lo, i_hi, j_lo, j_hi];
        let center = (
            corners.iter().map(|c| c.0).sum::<f64>() / 4.0,
            corners.iter().map(|c| c.1).sum::<f64>() / 4.0,
        );
        if wall_veto {
            // 墙图层长条改判墙：长边方向为中心线方向（线长为长边时
            // 沿线对方向，间距为长边时沿法向），短边即墙厚
            let long_dir = if avg_len >= p.spacing {
                p.dir
            } else {
                p.normal
            };
            let (ep_a, ep_b) = axis_endpoints(center, long_dir, long);
            out.push(
                make_candidate(
                    GeoKind::Wall,
                    0.72 + wall_thickness_adj_on(short, true),
                    center,
                    bounds_of(&corners),
                    long,
                    short,
                    avg_len * p.spacing,
                    format!("墙体·矩形环 长{long:.2}m 厚{:.0}mm", short * 1000.0),
                    &layers,
                    scale,
                )
                .with_endpoints_m(ep_a, ep_b, scale)
                .with_block_instance(same_block_instance(
                    [si.block_instance, sj.block_instance].into_iter(),
                )),
            );
            continue;
        }
        out.push(
            make_candidate(
                GeoKind::Column,
                0.84,
                center,
                bounds_of(&corners),
                long,
                short,
                avg_len * p.spacing,
                format!("柱·矩形环 {:.2}×{:.2}m", long, short),
                &layers,
                scale,
            )
            .with_block_instance(same_block_instance(
                [si.block_instance, sj.block_instance].into_iter(),
            )),
        );
    }
    out
}

/// 清理闭合环顶点：去重复点、去共线点。
fn clean_ring(pts: &[Pt]) -> Vec<Pt> {
    let mut out: Vec<Pt> = Vec::new();
    for &p in pts {
        if out.last().map(|&q| dist(p, q) > 1e-6).unwrap_or(true) {
            out.push(p);
        }
    }
    if out.len() > 1 && dist(out[0], *out.last().unwrap()) <= 1e-6 {
        out.pop();
    }
    loop {
        if out.len() < 4 {
            break;
        }
        let n = out.len();
        let mut removed = false;
        for i in 0..n {
            let prev = out[(i + n - 1) % n];
            let cur = out[i];
            let next = out[(i + 1) % n];
            let (v1, v2) = (sub(cur, prev), sub(next, cur));
            let (l1, l2) = (dot(v1, v1).sqrt(), dot(v2, v2).sqrt());
            if l1 > 1e-9
                && l2 > 1e-9
                && (cross(v1, v2) / (l1 * l2)).abs() < 0.01
                && dot(v1, v2) > 0.0
            {
                out.remove(i);
                removed = true;
                break;
            }
        }
        if !removed {
            break;
        }
    }
    out
}

/// 柱/墙：闭合多段线环（四边形或近矩形环）与圆。
fn detect_columns_and_rings(doc: &CadDocument, scale: f64) -> Vec<GeoCandidate> {
    let mut out = Vec::new();
    for prim in &doc.primitives {
        match prim {
            CadPrimitive::Circle {
                layer,
                cx,
                cy,
                r,
                block_instance,
                ..
            } => {
                if layer_excluded(doc, layer) {
                    continue;
                }
                let d = 2.0 * r * scale;
                // 圆柱：直径 0.2–1.5m；明确是梁/门窗/墙图层的圆不判柱
                // （墙层圆多为洞口/筒体轮廓）；家具/楼梯等非结构图层
                // 上的圆（圆桌等）也不判柱
                if !(0.2..=1.5).contains(&d)
                    || matches!(
                        classify_layer_category(layer),
                        ComponentCategory::Beam | ComponentCategory::DoorWindow
                    )
                    || classify_layer_category(layer).is_wall()
                    || (is_nonstructural_layer(layer)
                        && classify_layer_category(layer) != ComponentCategory::Column)
                {
                    continue;
                }
                let c = (*cx * scale, *cy * scale);
                let rm = r * scale;
                out.push(
                    make_candidate(
                        GeoKind::Column,
                        0.58,
                        c,
                        (c.0 - rm, c.1 - rm, c.0 + rm, c.1 + rm),
                        d,
                        d,
                        std::f64::consts::PI * rm * rm,
                        format!("柱·圆形 直径{d:.2}m"),
                        &[layer.as_str()],
                        scale,
                    )
                    .with_block_instance(*block_instance),
                );
            }
            CadPrimitive::Polyline {
                layer,
                pts,
                closed,
                block_instance,
                ..
            } => {
                if layer_excluded(doc, layer) || pts.len() < 3 {
                    continue;
                }
                let m: Vec<Pt> = pts.iter().map(|&(x, y)| (x * scale, y * scale)).collect();
                let is_ring = *closed || dist(m[0], *m.last().unwrap()) <= 0.03;
                if !is_ring {
                    continue;
                }
                let ring = clean_ring(&m);
                if ring.len() < 3 {
                    continue;
                }
                let area = polygon_area(&ring);
                let bounds = bounds_of(&ring);
                let center = (
                    ring.iter().map(|p| p.0).sum::<f64>() / ring.len() as f64,
                    ring.iter().map(|p| p.1).sum::<f64>() / ring.len() as f64,
                );
                let on_column_layer = classify_layer_category(layer) == ComponentCategory::Column;
                // 墙图层（剪力墙/砖墙等）矩形不判柱：长条改判墙，
                // 方矩形抑制（见 is_wall_layer_strip）
                let on_wall_layer = classify_layer_category(layer).is_wall();
                // 家具/楼梯等非结构图层上的矩形不判柱（细长环判墙时
                // 经非结构扣分默认不勾选，见 apply_layer_boost）
                let nonstructural = is_nonstructural_layer(layer) && !on_column_layer;
                if ring.len() == 4 {
                    let sides: Vec<f64> =
                        (0..4).map(|i| dist(ring[i], ring[(i + 1) % 4])).collect();
                    let a = (sides[0] + sides[2]) / 2.0;
                    let b = (sides[1] + sides[3]) / 2.0;
                    let (long, short) = (a.max(b), a.min(b));
                    // 对边近等长、对边近平行才算矩形/平行四边形环
                    let opp_ok = (sides[0] - sides[2]).abs() <= 0.15 * a.max(0.01)
                        && (sides[1] - sides[3]).abs() <= 0.15 * b.max(0.01);
                    if !opp_ok {
                        continue;
                    }
                    let rightish = (0..4).all(|i| {
                        let v1 = sub(ring[i], ring[(i + 3) % 4]);
                        let v2 = sub(ring[(i + 1) % 4], ring[i]);
                        let cos = dot(v1, v2) / (dot(v1, v1).sqrt() * dot(v2, v2).sqrt()).max(1e-9);
                        cos.abs() < 0.26 // 内角 75°–105°
                    });
                    // 判墙长条：细长墙肢条（短边即墙厚，与双线配对同
                    // 口径含 1mm 容差，名义 100/400mm 环的浮点短边可
                    // 略越界）图层未知也判墙；墙图层上放宽到长宽比
                    // ≥1.5、墙厚 ≤0.6m（1000×400 剪力墙肢、600×370
                    // 砖墙段不再误判柱）
                    let wall_strip = rightish
                        && ((0.099..=0.401).contains(&short)
                            && is_elongated_wall_strip(long, short)
                            || (on_wall_layer && is_wall_layer_strip(long, short)));
                    if on_column_layer && (0.15..=2.0).contains(&a) && (0.15..=2.0).contains(&b) {
                        out.push(
                            make_candidate(
                                GeoKind::Column,
                                if rightish { 0.88 } else { 0.78 },
                                center,
                                bounds,
                                long,
                                short,
                                area,
                                format!("柱·闭合四边形 {long:.2}×{short:.2}m"),
                                &[layer.as_str()],
                                scale,
                            )
                            .with_block_instance(*block_instance),
                        );
                    } else if wall_strip {
                        // 中心线方向取长边方向（a 边为 ring[0]->ring[1]，
                        // b 边为 ring[1]->ring[2]）
                        let long_vec = if a >= b {
                            sub(ring[1], ring[0])
                        } else {
                            sub(ring[2], ring[1])
                        };
                        let ll = dot(long_vec, long_vec).sqrt().max(1e-9);
                        let (ep_a, ep_b) =
                            axis_endpoints(center, (long_vec.0 / ll, long_vec.1 / ll), long);
                        out.push(
                            make_candidate(
                                GeoKind::Wall,
                                // 常用墙厚 0.84；非常用墙厚在未知图层压到
                                // 默认勾选线下，墙图层上不扣分（beta.18）
                                0.72 + wall_thickness_adj_on(
                                    short,
                                    classify_layer_category(layer).is_wall(),
                                ),
                                center,
                                bounds,
                                long,
                                short,
                                area,
                                format!("墙体·矩形环 长{long:.2}m 厚{:.0}mm", short * 1000.0),
                                &[layer.as_str()],
                                scale,
                            )
                            .with_endpoints_m(ep_a, ep_b, scale)
                            .with_block_instance(*block_instance),
                        );
                    } else if !nonstructural
                        && !on_wall_layer
                        && (0.2..=1.5).contains(&a)
                        && (0.2..=1.5).contains(&b)
                    {
                        out.push(
                            make_candidate(
                                GeoKind::Column,
                                if rightish { 0.88 } else { 0.76 },
                                center,
                                bounds,
                                long,
                                short,
                                area,
                                format!("柱·闭合四边形 {long:.2}×{short:.2}m"),
                                &[layer.as_str()],
                                scale,
                            )
                            .with_block_instance(*block_instance),
                        );
                    }
                } else {
                    // 多边形环：以 bounds 尺寸 + 面积填充率判读
                    let (w, h) = (bounds.2 - bounds.0, bounds.3 - bounds.1);
                    let (long, short) = (w.max(h), w.min(h));
                    let fill = if w * h > 1e-9 { area / (w * h) } else { 0.0 };
                    if on_column_layer
                        && (0.15..=2.0).contains(&w)
                        && (0.15..=2.0).contains(&h)
                        && fill >= 0.5
                    {
                        out.push(
                            make_candidate(
                                GeoKind::Column,
                                0.70,
                                center,
                                bounds,
                                long,
                                short,
                                area,
                                format!("柱·闭合环 {long:.2}×{short:.2}m"),
                                &[layer.as_str()],
                                scale,
                            )
                            .with_block_instance(*block_instance),
                        );
                    } else if !nonstructural
                        && !on_wall_layer
                        && (0.2..=1.5).contains(&w)
                        && (0.2..=1.5).contains(&h)
                        && fill >= 0.85
                    {
                        out.push(
                            make_candidate(
                                GeoKind::Column,
                                0.72,
                                center,
                                bounds,
                                long,
                                short,
                                area,
                                format!("柱·闭合环 {long:.2}×{short:.2}m"),
                                &[layer.as_str()],
                                scale,
                            )
                            .with_block_instance(*block_instance),
                        );
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// 门：弧 + 连在弧心的门扇直线。
fn detect_doors(
    doc: &CadDocument,
    segs: &[Seg],
    endpoints: &EndpointIndex,
    scale: f64,
) -> Vec<GeoCandidate> {
    let mut out = Vec::new();
    for prim in &doc.primitives {
        let CadPrimitive::Arc {
            layer,
            cx,
            cy,
            r,
            start_deg,
            end_deg,
            block_instance,
            ..
        } = prim
        else {
            continue;
        };
        if layer_excluded(doc, layer) {
            continue;
        }
        let rm = r * scale;
        if !(0.6..=1.5).contains(&rm) {
            continue;
        }
        let sweep = (end_deg - start_deg).rem_euclid(360.0);
        if !(45.0..=135.0).contains(&sweep) {
            continue;
        }
        let hinge = (*cx * scale, *cy * scale);
        // 门扇：一端在弧心附近、长度 ≈ 半径的直线，取最接近半径者
        let tol = (0.08 * rm).max(0.06);
        let leaf = endpoints
            .segs_near(hinge, tol)
            .into_iter()
            .map(|i| &segs[i])
            .filter(|s| (0.65 * rm..=1.35 * rm).contains(&s.len))
            .min_by(|a, b| {
                (a.len - rm)
                    .abs()
                    .partial_cmp(&(b.len - rm).abs())
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
        let Some(leaf) = leaf else { continue };
        // bounds：弧采样点 + 弧心 + 门扇端点
        let mut pts = vec![hinge, leaf.a, leaf.b];
        let steps = (sweep / 5.0).ceil() as usize;
        for k in 0..=steps {
            let ang = (start_deg + sweep * k as f64 / steps as f64).to_radians();
            pts.push((hinge.0 + rm * ang.cos(), hinge.1 + rm * ang.sin()));
        }
        // 洞口两端：铰点到扇端（门扇远离铰点的一端）
        let leaf_tip = if dist(leaf.a, hinge) >= dist(leaf.b, hinge) {
            leaf.a
        } else {
            leaf.b
        };
        let sweep_quality = 1.0 - ((sweep - 90.0).abs() / 45.0).min(1.0);
        let leaf_quality = 1.0 - ((leaf.len - rm).abs() / rm).min(1.0);
        let conf = 0.68 + 0.12 * sweep_quality + 0.10 * leaf_quality;
        out.push(
            make_candidate(
                GeoKind::Door,
                conf,
                hinge,
                bounds_of(&pts),
                rm,
                rm,
                0.0,
                format!("门·弧+门扇 扇宽{rm:.2}m"),
                &[layer.as_str(), leaf.layer.as_str()],
                scale,
            )
            .with_endpoints_m(hinge, leaf_tip, scale)
            .with_block_instance(*block_instance),
        );
    }
    out
}

/// 闭合环（ClosedRegionItem）补充候选：与多段线/圆的几何候选同位置时
/// 由去重合并；图层明确分类时尺寸范围放宽（异形柱等）。
fn detect_from_closed_regions(doc: &CadDocument, scale: f64) -> Vec<GeoCandidate> {
    let mut out = Vec::new();
    for stat in doc.layers.values() {
        if stat.semantic == LayerSemantic::NonQuantifiable {
            continue;
        }
        for region in &stat.closed_regions {
            if layer_excluded(doc, &region.layer) || !region.has_geometry() {
                continue;
            }
            let bounds_m = (
                region.bounds.0 * scale,
                region.bounds.1 * scale,
                region.bounds.2 * scale,
                region.bounds.3 * scale,
            );
            let (w, h) = (bounds_m.2 - bounds_m.0, bounds_m.3 - bounds_m.1);
            if w <= 0.0 || h <= 0.0 {
                continue;
            }
            let (long, short) = (w.max(h), w.min(h));
            // 闭合环长轴方向（bounds 推断，仅轴向环可靠；斜环 bounds
            // 两边接近时端点仅作近似定位，墙网络延伸容差可吸收）
            let axis_dir = if w >= h { (1.0, 0.0) } else { (0.0, 1.0) };
            let area = region.area_raw * scale * scale;
            let fill = area / (w * h);
            let mut center_m = (region.center.0 * scale, region.center.1 * scale);
            if center_m.0 < bounds_m.0
                || center_m.0 > bounds_m.2
                || center_m.1 < bounds_m.1
                || center_m.1 > bounds_m.3
            {
                center_m = (
                    (bounds_m.0 + bounds_m.2) / 2.0,
                    (bounds_m.1 + bounds_m.3) / 2.0,
                );
            }
            let cat = classify_layer_category(&region.layer);
            let layer = region.layer.as_str();
            // 家具/楼梯等非结构图层上的闭合环不判柱
            let nonstructural = is_nonstructural_layer(layer) && cat != ComponentCategory::Column;
            if cat == ComponentCategory::Column
                && (0.15..=2.0).contains(&w)
                && (0.15..=2.0).contains(&h)
                && fill >= 0.45
            {
                out.push(
                    make_candidate(
                        GeoKind::Column,
                        0.66,
                        center_m,
                        bounds_m,
                        long,
                        short,
                        area,
                        format!("柱·闭合环 {long:.2}×{short:.2}m"),
                        &[layer],
                        scale,
                    )
                    .with_block_instance(region.block_instance),
                );
            } else if ((0.08..=0.45).contains(&short)
                && long >= 0.6
                && (fill >= 0.8 || (cat.is_wall() && fill >= 0.55)))
                // 墙图层厚长条（墙厚 0.45–0.6m、长宽比 ≥1.5、近矩形
                // 填充）同样判墙，不落入下面的通用判柱
                || (cat.is_wall() && is_wall_layer_strip(long, short) && fill >= 0.8)
            {
                // 细长闭合环：墙肢（门窗图层的细长环交给门窗判读，不判墙）
                if cat != ComponentCategory::DoorWindow {
                    out.push(
                        make_candidate(
                            GeoKind::Wall,
                            // 常用墙厚 0.70；非常用墙厚未知图层压到线下，
                            // 墙图层闭合环不扣分且基础分更高（beta.18）
                            (if cat.is_wall() { 0.66 } else { 0.58 })
                                + wall_thickness_adj_on(short, cat.is_wall()),
                            center_m,
                            bounds_m,
                            long,
                            short,
                            area,
                            format!("墙体·闭合环 长{long:.2}m 厚{:.0}mm", short * 1000.0),
                            &[layer],
                            scale,
                        )
                        .with_endpoints_m(
                            axis_endpoints(center_m, axis_dir, long).0,
                            axis_endpoints(center_m, axis_dir, long).1,
                            scale,
                        )
                        .with_block_instance(region.block_instance),
                    );
                }
            } else if !nonstructural
                && !cat.is_wall()
                && (0.2..=1.5).contains(&w)
                && (0.2..=1.5).contains(&h)
                && fill >= 0.75
            {
                // 墙图层闭合环（剪力墙/砖墙方环等）不判柱，见上墙分支
                out.push(
                    make_candidate(
                        GeoKind::Column,
                        if fill >= 0.95 { 0.80 } else { 0.70 },
                        center_m,
                        bounds_m,
                        long,
                        short,
                        area,
                        format!("柱·闭合环 {long:.2}×{short:.2}m"),
                        &[layer],
                        scale,
                    )
                    .with_block_instance(region.block_instance),
                );
            } else if cat == ComponentCategory::DoorWindow
                && (0.5..=3.0).contains(&long)
                && short <= 0.6
            {
                // 图层名能分清门/窗才生成，避免「门窗」层含糊判读
                let kind = if layer.contains('窗') && !layer.contains('门') {
                    Some(GeoKind::Window)
                } else if layer.contains('门') && !layer.contains('窗') {
                    Some(GeoKind::Door)
                } else {
                    None
                };
                if let Some(kind) = kind {
                    out.push(
                        make_candidate(
                            kind,
                            0.60,
                            center_m,
                            bounds_m,
                            long,
                            short,
                            area,
                            format!("{}·闭合环 宽{long:.2}m", kind.label()),
                            &[layer],
                            scale,
                        )
                        .with_endpoints_m(
                            axis_endpoints(center_m, axis_dir, long).0,
                            axis_endpoints(center_m, axis_dir, long).1,
                            scale,
                        )
                        .with_block_instance(region.block_instance),
                    );
                }
            }
        }
    }
    out
}

/// 图块名命名惯例判读：M0921/FM1021→门、C1515→窗（中文 CAD 门窗
/// 编号：字母+宽高数字），KZ1/GZ2→柱。返回 None 表示名称无明确信息。
pub(crate) fn block_name_kind(name: &str) -> Option<GeoKind> {
    // 规格编号优先：M0921/FM1021→门、C1515/TC1515→窗
    // （前缀末字母 M=门、C=窗，见 parse_door_window_spec）
    if let Some((code, _, _)) = parse_door_window_spec(name) {
        let prefix: String = code
            .chars()
            .take_while(|c| c.is_ascii_alphabetic())
            .collect();
        // MC/MLC 门连窗按门计（与 gcsp-core 口径一致）
        return if prefix.ends_with('M') || prefix == "MC" || prefix == "MLC" {
            Some(GeoKind::Door)
        } else {
            Some(GeoKind::Window)
        };
    }
    let up = name.to_ascii_uppercase();
    if name.contains('窗') || up.contains("WINDOW") {
        return Some(GeoKind::Window);
    }
    if name.contains('门') || up.contains("DOOR") {
        return Some(GeoKind::Door);
    }
    if name.contains('柱') || up.contains("COLUMN") {
        return Some(GeoKind::Column);
    }
    let tokens: Vec<&str> = up
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
        .collect();
    for t in tokens {
        let bytes = t.as_bytes();
        let digit_at = |i: usize| bytes.get(i).map(|b| b.is_ascii_digit()).unwrap_or(false);
        if (t.starts_with("KZ")
            || t.starts_with("GZ")
            || t.starts_with("LZ")
            || t.starts_with("XZ")
            || t.starts_with("ZZ"))
            && digit_at(2)
        {
            return Some(GeoKind::Column);
        }
        // FM=防火门：FM1021 已由规格编号判读；FM乙 等无尺寸编号
        // 仍判门，但规格宽高不猜（spec_* 为 None）
        if t.starts_with("FM") {
            return Some(GeoKind::Door);
        }
        // M/C + 至少两位数字（M0921、C1515）；MC 门窗合称不判
        if t.len() >= 3 && digit_at(1) && digit_at(2) {
            match bytes[0] {
                b'M' => return Some(GeoKind::Door),
                b'C' => return Some(GeoKind::Window),
                _ => {}
            }
        }
    }
    None
}

/// 图块实例补充候选（低置信、无几何证据）：块名可辨门/窗/柱
/// （含 M0921、KZ1 命名惯例），或门窗/柱图层上名称含糊但图层可分时
/// 生成；门窗规格编号解析宽高（M0921 → 900×2100mm，length_m 取规格宽），
/// 无编号时名义尺寸从名称数字解析（如 DOOR_900 → 0.9m），
/// 解析不到用默认值。候选带 `block_instance` 且
/// `is_block_name_candidate=true`：同实例同类已有几何候选（块内弧/
/// 闭合矩形展开识别）时在去重阶段被抑制，同一实例只计一次。
fn detect_from_blocks(doc: &CadDocument, scale: f64) -> Vec<GeoCandidate> {
    let mut out = Vec::new();
    for (block_index, block) in doc.block_instances.iter().enumerate() {
        if layer_excluded(doc, &block.layer) {
            continue;
        }
        let layer_cat = classify_layer_category(&block.layer);
        let kind = match block_name_kind(&block.name) {
            // 家具/楼梯等非结构图层上的图块不判柱
            Some(GeoKind::Column)
                if is_nonstructural_layer(&block.layer)
                    && layer_cat != ComponentCategory::Column =>
            {
                continue;
            }
            Some(kind) => kind,
            None if layer_cat == ComponentCategory::DoorWindow => {
                if block.layer.contains('窗') && !block.layer.contains('门') {
                    GeoKind::Window
                } else if block.layer.contains('门') && !block.layer.contains('窗') {
                    GeoKind::Door
                } else {
                    continue; // 分不清门/窗，不猜
                }
            }
            None if layer_cat == ComponentCategory::Column => GeoKind::Column,
            None => continue,
        };
        // 名称中的数字：600–3000 按 mm，0.6–3.0 按 m；柱只认 ≥100 的
        // mm 数（KZ1 的「1」是编号不是尺寸）
        let mut nominal: Option<f64> = None;
        let mut num = String::new();
        for ch in block.name.chars().chain(std::iter::once(' ')) {
            if ch.is_ascii_digit() || ch == '.' {
                num.push(ch);
            } else {
                if let Ok(v) = num.parse::<f64>() {
                    if (100.0..=3000.0).contains(&v) && kind == GeoKind::Column {
                        nominal = Some(v / 1000.0);
                    } else if (600.0..=3000.0).contains(&v) {
                        nominal = Some(v / 1000.0);
                    } else if kind != GeoKind::Column && (0.6..=3.0).contains(&v) {
                        nominal = Some(v);
                    }
                }
                num.clear();
            }
        }
        // 规格编号（仅门/窗）：宽为 length_m，宽高填 spec_*；
        // FM乙 等不可解析者 spec 为 None，尺寸走名义/默认
        let spec = if matches!(kind, GeoKind::Door | GeoKind::Window) {
            parse_door_window_spec(&block.name)
        } else {
            None
        };
        let size = spec
            .as_ref()
            .map(|(_, width_mm, _)| width_mm / 1000.0)
            .or(nominal)
            .unwrap_or(match kind {
                GeoKind::Door => 0.9,
                GeoKind::Column => 0.5,
                _ => 1.5,
            });
        let center_m = (block.x * scale, block.y * scale);
        let half = size / 2.0;
        let (width_m, area_m2) = if kind == GeoKind::Column {
            (size, size * size)
        } else {
            (0.0, 0.0)
        };
        out.push(
            make_candidate(
                kind,
                0.52,
                center_m,
                (
                    center_m.0 - half,
                    center_m.1 - half,
                    center_m.0 + half,
                    center_m.1 + half,
                ),
                size,
                width_m,
                area_m2,
                match &spec {
                    Some((code, width_mm, height_mm)) => format!(
                        "{}·图块 {} {code} {width_mm:.0}×{height_mm:.0}mm",
                        kind.label(),
                        block.name
                    ),
                    None => format!("{}·图块 {} 宽{size:.2}m", kind.label(), block.name),
                },
                &[block.layer.as_str()],
                scale,
            )
            .with_spec(
                spec.as_ref().map(|(code, _, _)| code.clone()),
                spec.as_ref().map(|(_, width_mm, _)| *width_mm),
                spec.as_ref().map(|(_, _, height_mm)| *height_mm),
            )
            .with_block_instance(Some(block_index))
            .as_block_name_candidate(),
        );
    }
    out
}

// ---------- 合并：跨类抑制 + 同类去重 ----------

/// 跨类抑制：同位置重叠的墙/柱候选按图层类别取舍，只留一类，
/// 防同一矩形既计混凝土墙又计柱（剪力墙肢误判柱的根源之一：
/// 旧逻辑无条件删墙留柱）。
/// - 墙在墙图层（剪力墙/砖墙等）、柱不在柱图层：留墙删柱；
/// - 柱在柱图层、墙不在墙图层：留柱删墙（柱边双线不报墙）；
/// - 两者图层都吻合或都不吻合：先看反证（柱候选源自墙图层
///   则留墙，反之留柱），再以长宽比裁决——细长条（比 ≥3、
///   短边 ≤0.401m）留墙；都吻合时长宽比 ≥2.5 也留墙，其余
///   紧凑矩形留柱。
/// 重叠口径：墙中心落在柱 bounds 内且墙长不超出柱长 15%+50mm，
/// 或两者 bounds IoU >0.5。长墙端部/中部嵌柱时墙长远超柱长、
/// IoU 低，不触发取舍，两者都保留（墙柱重叠体积由墙网络扣减）。
/// 窗口径不变：落在窗 bounds 内的墙候选多半是窗框线，删除；
/// 与窗高度重合的柱候选多半是窗框矩形，删除。
fn suppress_cross_kind(cands: Vec<GeoCandidate>, scale: f64) -> Vec<GeoCandidate> {
    // (类别, 图层分类, bounds 米制, 中心米制, 长, 宽)
    type Snap = (
        GeoKind,
        ComponentCategory,
        (f64, f64, f64, f64),
        Pt,
        f64,
        f64,
    );
    let snap = |c: &GeoCandidate| -> Snap {
        (
            c.kind,
            classify_layer_category(&c.layer),
            (
                c.bounds.0 * scale,
                c.bounds.1 * scale,
                c.bounds.2 * scale,
                c.bounds.3 * scale,
            ),
            (c.center.0 * scale, c.center.1 * scale),
            c.length_m,
            c.width_m,
        )
    };
    let walls: Vec<Snap> = cands
        .iter()
        .filter(|c| c.kind == GeoKind::Wall)
        .map(snap)
        .collect();
    let columns: Vec<Snap> = cands
        .iter()
        .filter(|c| c.kind == GeoKind::Column)
        .map(snap)
        .collect();
    let windows: Vec<Snap> = cands
        .iter()
        .filter(|c| c.kind == GeoKind::Window)
        .map(snap)
        .collect();
    // 墙/柱同位置重叠（见函数头口径）
    let wall_col_overlap = |wall: &Snap, col: &Snap| {
        let (wb, wc, wlen) = (wall.2, wall.3, wall.4);
        let (cb, clen) = (col.2, col.4);
        (wc.0 >= cb.0.min(cb.2) - 0.03
            && wc.0 <= cb.0.max(cb.2) + 0.03
            && wc.1 >= cb.1.min(cb.3) - 0.03
            && wc.1 <= cb.1.max(cb.3) + 0.03
            && wlen <= clen * 1.15 + 0.05)
            || bounds_iou(wb, cb) > 0.5
    };
    // 重叠时墙是否胜出（true 删柱留墙，false 删墙留柱）
    let wall_wins = |wall: &Snap, col: &Snap| {
        let wall_match = wall.1.is_wall();
        let col_match = col.1 == ComponentCategory::Column;
        match (wall_match, col_match) {
            (true, false) => true,
            (false, true) => false,
            _ => {
                // 反证：候选源自对方图层者落败
                let col_on_wall_layer = col.1.is_wall();
                let wall_on_col_layer = wall.1 == ComponentCategory::Column;
                if col_on_wall_layer && !wall_on_col_layer {
                    return true;
                }
                if wall_on_col_layer && !col_on_wall_layer {
                    return false;
                }
                // 长宽比裁决：细长条是墙肢，紧凑矩形是柱
                let (long, short) = (col.4.max(col.5), col.4.min(col.5));
                is_elongated_wall_strip(long, short)
                    || (wall_match && col_match && short > 0.0 && long / short >= 2.5)
            }
        }
    };
    cands
        .into_iter()
        .filter(|c| {
            let s = snap(c);
            match c.kind {
                GeoKind::Wall => {
                    // 窗框线不报墙
                    let in_window = windows.iter().any(|w| {
                        s.3.0 >= w.2.0 - 0.03
                            && s.3.0 <= w.2.2 + 0.03
                            && s.3.1 >= w.2.1 - 0.03
                            && s.3.1 <= w.2.3 + 0.03
                            && s.4 <= w.4 * 1.15 + 0.05
                    });
                    !in_window
                        && !columns
                            .iter()
                            .any(|col| wall_col_overlap(&s, col) && !wall_wins(&s, col))
                }
                GeoKind::Column => {
                    let window_frame = windows.iter().any(|w| bounds_iou(s.2, w.2) > 0.5);
                    !window_frame
                        && !walls
                            .iter()
                            .any(|wall| wall_col_overlap(wall, &s) && wall_wins(wall, &s))
                }
                _ => true,
            }
        })
        .collect()
}

/// 共线相邻墙段合并的纵向最大间隙（米）：小于此值（或纵向重叠）视为
/// 同一面墙被图元打断/分段绘制；门洞（≥0.7m）等真实开口不会被并掉。
pub const WALL_MERGE_MAX_GAP_M: f64 = 0.3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WallAxis {
    Horizontal,
    Vertical,
}

/// 墙候选在米制下的轴向跨度：沿墙方向区间 + 横向中心线位置。
#[derive(Debug, Clone, Copy)]
struct WallSpan {
    axis: WallAxis,
    along: (f64, f64),
    lateral_center: f64,
}

/// 由 bounds 推断墙的轴向跨度。仅近轴向（水平/竖直）墙参与合并：
/// bounds 短边应接近墙厚、长边接近墙长；斜墙 bounds 两边都远大于
/// 墙厚，返回 None 原样保留，避免把斜墙误并（方向信息在候选里
/// 未单独保存，bounds 是唯一依据）。
fn wall_span(c: &GeoCandidate, scale: f64) -> Option<WallSpan> {
    if c.kind != GeoKind::Wall
        || !c.length_m.is_finite()
        || c.length_m <= 0.0
        || !c.width_m.is_finite()
        || c.width_m <= 0.0
    {
        return None;
    }
    let bw = (c.bounds.2 - c.bounds.0).abs() * scale;
    let bh = (c.bounds.3 - c.bounds.1).abs() * scale;
    let (axis, long_b, short_b) = if bw >= bh {
        (WallAxis::Horizontal, bw, bh)
    } else {
        (WallAxis::Vertical, bh, bw)
    };
    // 允许轻微倾斜/绘图误差：短边超出墙厚 0.15m 以上即视为斜墙
    if short_b > c.width_m + 0.15 || long_b < 0.8 * c.length_m {
        return None;
    }
    let center_m = (c.center.0 * scale, c.center.1 * scale);
    let (along, lateral_center) = match axis {
        WallAxis::Horizontal => (
            (
                c.bounds.0.min(c.bounds.2) * scale,
                c.bounds.0.max(c.bounds.2) * scale,
            ),
            center_m.1,
        ),
        WallAxis::Vertical => (
            (
                c.bounds.1.min(c.bounds.3) * scale,
                c.bounds.1.max(c.bounds.3) * scale,
            ),
            center_m.0,
        ),
    };
    Some(WallSpan {
        axis,
        along,
        lateral_center,
    })
}

/// 两段墙是否可合并：同方向（同轴向，垂直墙不并）、墙厚接近、
/// 横向中心线偏移小于墙厚量级（取半墙厚、下限 0.06m，平行双墙
/// 间距超过墙厚时偏移必然超限，不会误并）、纵向间隙 < 0.3m 或重叠。
/// 墙候选证据组（beta.5）：合并/去重不得跨组——S-结构参照与
/// 建筑墙共线重叠时并成一段会丢材质证据、点取定位到错误图层；
/// 楼梯/看线等非墙图层与真墙同理。组 = (S参照, 非墙排除层)；
/// 图层类别差异（如 0 层重复墙线与 WALL 层）不设防，保持旧
/// 去重口径防重复计量。
fn wall_evidence_group(c: &GeoCandidate) -> (bool, bool) {
    (
        is_structural_reference_layer(&c.layer),
        non_wall_layer_exclusion(&c.layer).is_some(),
    )
}

fn walls_mergeable(a: &GeoCandidate, sa: &WallSpan, b: &GeoCandidate, sb: &WallSpan) -> bool {
    if sa.axis != sb.axis {
        return false;
    }
    if wall_evidence_group(a) != wall_evidence_group(b) {
        return false;
    }
    let min_width = a.width_m.min(b.width_m);
    if (a.width_m - b.width_m).abs() > 0.08_f64.max(0.4 * min_width) {
        return false;
    }
    let lateral_tol = (0.5 * min_width).max(0.06);
    if (sa.lateral_center - sb.lateral_center).abs() > lateral_tol {
        return false;
    }
    // 纵向间隙：>0 为净间隙，<=0 为重叠
    let gap = sa.along.0.max(sb.along.0) - sa.along.1.min(sb.along.1);
    gap < WALL_MERGE_MAX_GAP_M
}

/// 共线相邻墙段合并：真实图纸里一面长墙常被打断成许多小块候选
/// （如墙块 #164–180），逐块入表既碎又易重复计量。把同方向、
/// 横向偏移小、纵向间隙 <0.3m 或重叠的墙段（传递闭包）并为一条：
/// 长度取并集跨度，墙厚/置信度/横向中心取长度加权平均，
/// bounds 取并集，图层取最长一段的。非墙候选与斜墙原样保留。
/// 合并后调用方应再跑一遍同类去重（detect 入口已如此）。
fn merge_collinear_walls(cands: Vec<GeoCandidate>, scale: f64) -> Vec<GeoCandidate> {
    let mut out: Vec<GeoCandidate> = Vec::new();
    let mut walls: Vec<GeoCandidate> = Vec::new();
    for c in cands {
        if c.kind == GeoKind::Wall {
            walls.push(c);
        } else {
            out.push(c);
        }
    }
    let spans: Vec<Option<WallSpan>> = walls.iter().map(|c| wall_span(c, scale)).collect();
    // 并查集：传递合并 A-B、B-C 相邻则 A、B、C 同属一面墙
    let mut parent: Vec<usize> = (0..walls.len()).collect();
    fn find(parent: &mut [usize], mut i: usize) -> usize {
        while parent[i] != i {
            parent[i] = parent[parent[i]];
            i = parent[i];
        }
        i
    }
    for i in 0..walls.len() {
        for j in (i + 1)..walls.len() {
            if let (Some(si), Some(sj)) = (&spans[i], &spans[j]) {
                if walls_mergeable(&walls[i], si, &walls[j], sj) {
                    let (ri, rj) = (find(&mut parent, i), find(&mut parent, j));
                    if ri != rj {
                        parent[ri] = rj;
                    }
                }
            }
        }
    }
    let mut groups: std::collections::BTreeMap<usize, Vec<usize>> =
        std::collections::BTreeMap::new();
    for i in 0..walls.len() {
        let r = find(&mut parent, i);
        groups.entry(r).or_default().push(i);
    }
    for (_, idxs) in groups {
        if idxs.len() == 1 {
            out.push(walls[idxs[0]].clone());
            continue;
        }
        let axis = spans[idxs[0]].expect("合并组内墙必有轴向跨度").axis;
        let along_min = idxs
            .iter()
            .map(|&i| spans[i].unwrap().along.0)
            .fold(f64::INFINITY, f64::min);
        let along_max = idxs
            .iter()
            .map(|&i| spans[i].unwrap().along.1)
            .fold(f64::NEG_INFINITY, f64::max);
        let total_len: f64 = idxs.iter().map(|&i| walls[i].length_m).sum();
        let weight = |i: usize| {
            if total_len > 0.0 {
                walls[i].length_m / total_len
            } else {
                1.0 / idxs.len() as f64
            }
        };
        let width_m: f64 = idxs.iter().map(|&i| walls[i].width_m * weight(i)).sum();
        let confidence: f64 = idxs
            .iter()
            .map(|&i| walls[i].confidence * weight(i))
            .sum::<f64>()
            .clamp(0.0, 0.98);
        let lateral: f64 = idxs
            .iter()
            .map(|&i| spans[i].unwrap().lateral_center * weight(i))
            .sum();
        let length_m = (along_max - along_min).max(0.0);
        let center_m = match axis {
            WallAxis::Horizontal => ((along_min + along_max) / 2.0, lateral),
            WallAxis::Vertical => (lateral, (along_min + along_max) / 2.0),
        };
        let mut bounds = walls[idxs[0]].bounds;
        for &i in &idxs[1..] {
            let b = walls[i].bounds;
            bounds.0 = bounds.0.min(b.0);
            bounds.1 = bounds.1.min(b.1);
            bounds.2 = bounds.2.max(b.2);
            bounds.3 = bounds.3.max(b.3);
        }
        let longest = idxs
            .iter()
            .max_by(|&&a, &&b| {
                walls[a]
                    .length_m
                    .partial_cmp(&walls[b].length_m)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .copied()
            .unwrap();
        out.push(GeoCandidate {
            kind: GeoKind::Wall,
            confidence,
            center: (center_m.0 / scale, center_m.1 / scale),
            bounds,
            length_m,
            area_m2: length_m * width_m,
            width_m,
            label: format!(
                "墙体·合并{}段 长{:.2}m 厚{:.0}mm",
                idxs.len(),
                length_m,
                width_m * 1000.0
            ),
            layer: walls[longest].layer.clone(),
            // 合并段同属一个图块实例时保留来源，否则为跨实例合并
            block_instance: same_block_instance(idxs.iter().map(|&i| walls[i].block_instance)),
            is_block_name_candidate: false,
            // 合并后中心线两端：并集跨度两端（横向取加权中心线）
            endpoints: Some(match axis {
                WallAxis::Horizontal => (
                    (along_min / scale, lateral / scale),
                    (along_max / scale, lateral / scale),
                ),
                WallAxis::Vertical => (
                    (lateral / scale, along_min / scale),
                    (lateral / scale, along_max / scale),
                ),
            }),
            spec_code: None,
            spec_width_mm: None,
            spec_height_mm: None,
            // 合并段混凝土墙标志取长度加权多数（beta.29）
            is_concrete_wall: {
                let concrete_len: f64 = idxs
                    .iter()
                    .filter(|&&i| walls[i].is_concrete_wall)
                    .map(|&i| walls[i].length_m)
                    .sum();
                total_len > 0.0 && concrete_len * 2.0 >= total_len
            },
            // 材质/排除由识别后处理统一判定（合并时证据未齐）
            material_class: WallMaterialClass::Unassigned,
            material_basis: String::new(),
            exclusion_reason: None,
        });
    }
    out
}

/// 同类去重：中心距 < 0.3m 或 bounds IoU > 0.5 视为同一构件，
/// 按置信度从高到低贪心保留（即保留置信度高者）。
/// 另：同一图块实例同类候选中，图块名候选（无几何证据）与几何候选
/// 视为同一构件（不论中心距——块基点未必在构件中心），几何候选
/// 优先；同实例的多个几何候选（如双扇门块）不因此互杀。
fn dedupe_candidates(cands: Vec<GeoCandidate>, scale: f64) -> Vec<GeoCandidate> {
    // 先剔除已有同实例同类几何候选的图块名候选（置信度排序无关）
    let geo_instances: HashSet<(usize, GeoKind)> = cands
        .iter()
        .filter(|c| !c.is_block_name_candidate)
        .filter_map(|c| c.block_instance.map(|i| (i, c.kind)))
        .collect();
    let mut sorted: Vec<GeoCandidate> = cands
        .into_iter()
        .filter(|c| {
            !(c.is_block_name_candidate
                && c.block_instance
                    .map(|i| geo_instances.contains(&(i, c.kind)))
                    .unwrap_or(false))
        })
        .collect();
    sorted.sort_by(|a, b| {
        b.confidence
            .partial_cmp(&a.confidence)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut kept: Vec<GeoCandidate> = Vec::new();
    for cand in sorted {
        let dup_at = kept.iter().position(|k| {
            k.kind == cand.kind
                // beta.5：墙候选跨证据组不去重（S-参照/非墙层与
                // 建筑墙重叠保留两者，前者默认排除防双计；否则
                // 砖墙会被 S-候选抑制、点取定位不到砖墙）
                && (cand.kind != GeoKind::Wall
                    || wall_evidence_group(k) == wall_evidence_group(&cand))
                && (dist(k.center, cand.center) * scale < 0.3
                    || bounds_iou(k.bounds, cand.bounds) > 0.5)
        });
        match dup_at {
            None => kept.push(cand),
            Some(i) => {
                // 被抑制的重复候选若带规格/端点而保留者没有，转移过去
                // （如图块名候选的 M0921 规格转给几何门候选）
                if kept[i].spec_code.is_none() && cand.spec_code.is_some() {
                    kept[i].spec_code = cand.spec_code;
                    kept[i].spec_width_mm = cand.spec_width_mm;
                    kept[i].spec_height_mm = cand.spec_height_mm;
                }
                if kept[i].endpoints.is_none() {
                    kept[i].endpoints = cand.endpoints;
                }
            }
        }
    }
    kept
}

/// 点到线段距离（米制）。
fn point_seg_dist_m(p: Pt, a: Pt, b: Pt) -> f64 {
    let d = sub(b, a);
    let len2 = dot(d, d);
    let t = if len2 > 0.0 {
        (dot(sub(p, a), d) / len2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    dist(p, (a.0 + t * d.0, a.1 + t * d.1))
}

/// 两线段最近距离（米制；相交时端点距不为 0 的情形由调用方
/// 阈值容忍——连通/孤立判定阈值远大于墙厚量级）。
fn seg_seg_dist_m(a1: Pt, a2: Pt, b1: Pt, b2: Pt) -> f64 {
    point_seg_dist_m(a1, b1, b2)
        .min(point_seg_dist_m(a2, b1, b2))
        .min(point_seg_dist_m(b1, a1, a2))
        .min(point_seg_dist_m(b2, a1, a2))
}

fn wall_centerline_m(c: &GeoCandidate, scale: f64) -> Option<(Pt, Pt)> {
    c.endpoints
        .map(|(a, b)| ((a.0 * scale, a.1 * scale), (b.0 * scale, b.1 * scale)))
}

/// beta.6 井道类图层（楼梯/电梯/井道/看线）：其线条是核心筒
/// 位置证据（墙围合井道），不是墙本身。墙类图层（如「楼梯间
/// 墙」）不算井道线；防火分区/设备线不算（非核心筒位置证据）。
fn is_shaft_layer(layer: &str) -> bool {
    if classify_layer_category(layer).is_wall() {
        return false;
    }
    let seg = layer.rsplit("$0$").next().unwrap_or(layer);
    let up = seg.to_ascii_uppercase();
    ["STAIR", "STEP", "RAIL", "EVTR", "ELEV", "LIFT", "ESCALATOR"]
        .iter()
        .any(|k| up.contains(k))
        || [
            "楼梯",
            "踏步",
            "台阶",
            "扶手",
            "栏杆",
            "电梯",
            "井道",
            "扶梯",
            "楼梯井",
            "设备井",
            "管井",
            "看线",
        ]
        .iter()
        .any(|k| seg.contains(k))
}

/// beta.6 核心筒位置判定（Hardy 评审 1）：通用建筑墙图层
/// 180–245mm 墙（典型 200）若处核心筒位置——紧邻电梯/楼梯
/// 井道线、围合小筒体且两端转角相连、或两端连柱且两端转角
/// 成筒——且无 S-轮廓重合等混凝土证据，不得默认按砌体，
/// 标待指认并在依据写明缺什么证据。普通隔墙位置（无上述
/// 上下文）仍按建筑墙层判砌体；明确砌体图层名（砖/填充等）
/// 是材料证据，不走本判定（调用方已排除）。S-结构轮廓在
/// 本墙 6m 内存在却不重合（调用方已处理重合 ≥25%）是反证
/// ——该区域结构墙已被 S 轮廓标出、本墙不在其中——不转
/// 待指认（真图图幅1 核心筒周边砌体隔墙即此情形，beta.6
/// 首版无此门控误转 26 段/56m）；无 S 覆盖才按位置存疑。
/// 返回 Some(位置理由) 表示疑核心筒。阈值取保守值：井道线
/// 距墙中心线 ≤0.5m（墙面贴井道）；围合对墙距 1.6–4.5m
/// （井道/小筒尺度，普通房间对墙多 >4.5m 或无柱/井道文字
/// 佐证不触发）；连柱成筒限段长 ≤6.5m（框架开间填充墙多
/// 更长且无两端转角围合）。
#[allow(clippy::too_many_arguments)]
fn core_context_reason(
    centerline: (Pt, Pt),
    length_m: f64,
    shaft_edges: &[(Pt, Pt)],
    s_edges: &[(Pt, Pt)],
    shaft_texts: &[(Pt, String)],
    wall_lines: &[(Pt, Pt)],
    col_bounds: &[(f64, f64, f64, f64)],
) -> Option<String> {
    let (a, b) = centerline;
    let len = dist(a, b).max(1e-9);
    let dir = ((b.0 - a.0) / len, (b.1 - a.1) / len);
    // S-轮廓邻近反证：6m 内有 S 边且未重合（重合≥25% 已在
    // 调用方先行判剪力/待指认）→ 本墙不在结构墙轮廓内，
    // 保持砌体，不按核心筒位置存疑
    for &(e1, e2) in s_edges {
        if (a.0.min(b.0) - e1.0.max(e2.0)).max(e1.0.min(e2.0) - a.0.max(b.0)) > 6.0
            || (a.1.min(b.1) - e1.1.max(e2.1)).max(e1.1.min(e2.1) - a.1.max(b.1)) > 6.0
        {
            continue;
        }
        if seg_seg_dist_m(a, b, e1, e2) <= 6.0 {
            return None;
        }
    }
    // 井道线邻接：采样中心线，须有 ≥35% 段长贴井道线
    // （≤0.5m）才算围合井道；长墙仅在端部擦过井道角不算
    // （真图 8.6m 长墙擦井道曾整段误转，beta.6 收紧）。
    let near_shaft: Vec<(Pt, Pt)> = shaft_edges
        .iter()
        .copied()
        .filter(|&(e1, e2)| {
            (a.0.min(b.0) - e1.0.max(e2.0)).max(e1.0.min(e2.0) - a.0.max(b.0)) <= 0.6
                && (a.1.min(b.1) - e1.1.max(e2.1)).max(e1.1.min(e2.1) - a.1.max(b.1)) <= 0.6
        })
        .collect();
    if !near_shaft.is_empty() {
        let n = ((len / 0.2).ceil() as usize).clamp(2, 100);
        let mut hit = 0usize;
        let mut shaft_dist = f64::INFINITY;
        for i in 0..=n {
            let t = i as f64 / n as f64;
            let pt = (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t);
            let d = near_shaft
                .iter()
                .map(|&(e1, e2)| point_seg_dist_m(pt, e1, e2))
                .fold(f64::INFINITY, f64::min);
            shaft_dist = shaft_dist.min(d);
            if d <= 0.5 {
                hit += 1;
            }
        }
        let frac = hit as f64 / (n + 1) as f64;
        if frac >= 0.35 {
            return Some(format!(
                "紧邻电梯/楼梯井道线（最近距墙中心线{shaft_dist:.2}m、{:.0}%段长贴井道）疑核心筒/井道围合墙",
                frac * 100.0
            ));
        }
    }
    // 井道文字邻近（短标签才算，说明文字已在收集时排除）
    let mut text_near: Option<(f64, &str)> = None;
    for (pt, txt) in shaft_texts {
        let d = point_seg_dist_m(*pt, a, b);
        if d <= 3.0 && text_near.map(|(bd, _)| d < bd).unwrap_or(true) {
            text_near = Some((d, txt.as_str()));
        }
    }
    // 两端转角（垂直墙在端点 0.35m 内相连）与围合对墙
    let mut perp_ends = 0usize;
    for end in [a, b] {
        let hit = wall_lines.iter().any(|&(w1, w2)| {
            if dist(w1, a) < 1e-6 && dist(w2, b) < 1e-6 {
                return false; // 自身
            }
            let wl = dist(w1, w2).max(1e-9);
            let wd = ((w2.0 - w1.0) / wl, (w2.1 - w1.1) / wl);
            (dir.0 * wd.0 + dir.1 * wd.1).abs() < 0.35 && point_seg_dist_m(end, w1, w2) <= 0.35
        });
        if hit {
            perp_ends += 1;
        }
    }
    let enclosed_small = length_m <= 6.0
        && wall_lines.iter().any(|&(w1, w2)| {
            let wl = dist(w1, w2).max(1e-9);
            let wd = ((w2.0 - w1.0) / wl, (w2.1 - w1.1) / wl);
            if (dir.0 * wd.0 + dir.1 * wd.1).abs() < 0.9 {
                return false; // 须平行对墙
            }
            // 对墙中心距（法向）与投影重叠
            let mid = ((w1.0 + w2.0) / 2.0, (w1.1 + w2.1) / 2.0);
            let rel = (mid.0 - a.0, mid.1 - a.1);
            let normal_dist = (rel.0 * -dir.1 + rel.1 * dir.0).abs();
            if !(1.6..=4.5).contains(&normal_dist) {
                return false;
            }
            let proj = |p: Pt| (p.0 - a.0) * dir.0 + (p.1 - a.1) * dir.1;
            let (p1, p2) = (proj(w1), proj(w2));
            let overlap = p1.max(p2).min(len) - p1.min(p2).max(0.0);
            overlap >= 0.5 * len.min(wl)
        });
    // 两端连柱（端点距柱 bounds ≤0.4m）
    let col_ends = [a, b]
        .iter()
        .filter(|end| {
            col_bounds.iter().any(|&(x0, y0, x1, y1)| {
                let dx = (x0.min(x1) - end.0).max(end.0 - x0.max(x1)).max(0.0);
                let dy = (y0.min(y1) - end.1).max(end.1 - y0.max(y1)).max(0.0);
                dx.hypot(dy) <= 0.4
            })
        })
        .count();
    if let Some((d, txt)) = text_near.filter(|(d, _)| *d <= 1.6) {
        if perp_ends == 2 || enclosed_small || col_ends >= 1 {
            return Some(format!(
                "邻「{txt}」标注（距墙{d:.1}m）且围合/转角成筒，疑核心筒墙"
            ));
        }
    }
    if enclosed_small && perp_ends == 2 && (col_ends >= 1 || text_near.is_some()) {
        return Some("与对墙围合小筒体（对墙距≤4.5m）且两端转角相连，疑核心筒墙".into());
    }
    if col_ends == 2 && perp_ends == 2 && length_m <= 6.5 {
        return Some("两端与柱相连且两端转角围合成筒，疑核心筒墙".into());
    }
    None
}

/// 墙材质判定 + 排除后处理（beta.5）：在合并/去重后统一跑，
/// 证据齐全才判（见 [`WallMaterialClass`]）。口径：
/// - 楼梯/看线/电梯/防火分区等非墙图层 → 排除（置信封顶
///   0.45 默认不勾），材质待指认；
/// - S-结构参照墙 → 混凝土剪力墙，但与建筑墙重叠疑重复，
///   带排除原因默认不勾（置信封顶 0.55），防双计；
/// - 建筑墙与 S-结构墙轮廓平行贴合重合 ≥55% → 混凝土
///   剪力墙（真图核心筒墙画在建筑 WALL 层、靠 S 轮廓识别）；
///   重合 25–55% → 待指认（段内可能混剪力/砌体）；
/// - 剪力墙/核心筒图层名 → 剪力墙；混凝土/砼图层名 →
///   混凝土墙；砖/砌体/填充墙图层名 → 砌体；
/// - 建筑墙图层且厚 ≤245mm、无混凝土证据 → 砌体；但
///   180–245mm 通用墙层墙处核心筒位置（井道邻接/围合筒体/
///   连柱成筒，见 `core_context_reason`）→ 待指认（beta.6，
///   依据写明缺 S-轮廓等证据，不默认砌体）；
///   厚 ≥250mm 且与柱（柱类图层柱）相连 → 剪力墙；
///   厚墙无相连证据/非墙图层 → 待指认，不冒充砌体；
/// - 与平面主体不连通的孤立簇（连通阈值 2.5m 下非主体簇，
///   总长 ≤ 主体 3% 且距主体 ≥5m，如标高表/示意图线条）
///   → 排除；主体总长 <50m 时不启用（小图/合成图防误排）。
fn classify_wall_materials(doc: &CadDocument, cands: &mut [GeoCandidate], scale: f64) {
    // S-结构参照墙轮廓边（米制）
    let mut s_edges: Vec<(Pt, Pt)> = Vec::new();
    for prim in &doc.primitives {
        if !is_structural_reference_layer(prim.layer())
            || !classify_layer_category(prim.layer()).is_wall()
        {
            continue;
        }
        match prim {
            CadPrimitive::Line { x1, y1, x2, y2, .. } => {
                s_edges.push(((*x1 * scale, *y1 * scale), (*x2 * scale, *y2 * scale)));
            }
            CadPrimitive::Polyline { pts, closed, .. } => {
                for w in pts.windows(2) {
                    s_edges.push((
                        (w[0].0 * scale, w[0].1 * scale),
                        (w[1].0 * scale, w[1].1 * scale),
                    ));
                }
                if *closed && pts.len() > 2 {
                    s_edges.push((
                        (pts[pts.len() - 1].0 * scale, pts[pts.len() - 1].1 * scale),
                        (pts[0].0 * scale, pts[0].1 * scale),
                    ));
                }
            }
            _ => {}
        }
    }
    s_edges.retain(|&(a, b)| dist(a, b) >= 0.05);
    // 柱类图层柱 bounds（米制）：厚墙与柱相连证据只认这类柱，
    // 未知图层矩形（家具/索引框）不作证据
    let col_bounds: Vec<(f64, f64, f64, f64)> = cands
        .iter()
        .filter(|c| {
            c.kind == GeoKind::Column
                && classify_layer_category(&c.layer) == ComponentCategory::Column
        })
        .map(|c| {
            (
                c.bounds.0 * scale,
                c.bounds.1 * scale,
                c.bounds.2 * scale,
                c.bounds.3 * scale,
            )
        })
        .collect();

    // beta.6 核心筒位置证据：井道线段 + 井道短标签文字 +
    // 全部墙中心线（转角/围合判定用）
    let mut shaft_edges: Vec<(Pt, Pt)> = Vec::new();
    for prim in &doc.primitives {
        if !is_shaft_layer(prim.layer()) {
            continue;
        }
        match prim {
            CadPrimitive::Line { x1, y1, x2, y2, .. } => {
                shaft_edges.push(((*x1 * scale, *y1 * scale), (*x2 * scale, *y2 * scale)));
            }
            CadPrimitive::Polyline { pts, closed, .. } => {
                for w in pts.windows(2) {
                    shaft_edges.push((
                        (w[0].0 * scale, w[0].1 * scale),
                        (w[1].0 * scale, w[1].1 * scale),
                    ));
                }
                if *closed && pts.len() > 2 {
                    shaft_edges.push((
                        (pts[pts.len() - 1].0 * scale, pts[pts.len() - 1].1 * scale),
                        (pts[0].0 * scale, pts[0].1 * scale),
                    ));
                }
            }
            _ => {}
        }
    }
    shaft_edges.retain(|&(a, b)| dist(a, b) >= 0.05);
    let shaft_texts: Vec<(Pt, String)> = doc
        .text_items
        .iter()
        .filter(|t| {
            let txt = t.text.trim();
            txt.chars().count() <= 12
                && ["电梯", "楼梯", "核心筒", "井道", "管道井", "前室"]
                    .iter()
                    .any(|k| txt.contains(k))
        })
        .map(|t| ((t.x * scale, t.y * scale), t.text.trim().to_string()))
        .collect();
    let wall_lines: Vec<(Pt, Pt)> = cands
        .iter()
        .filter(|c| c.kind == GeoKind::Wall)
        .filter_map(|c| wall_centerline_m(c, scale))
        .collect();

    // 孤立簇（平面主体外示意/表格线条）
    let wall_idx: Vec<usize> = cands
        .iter()
        .enumerate()
        .filter(|(_, c)| c.kind == GeoKind::Wall && wall_centerline_m(c, scale).is_some())
        .map(|(i, _)| i)
        .collect();
    let mut isolated: HashMap<usize, String> = HashMap::new();
    if wall_idx.len() >= 8 {
        let lines: Vec<(Pt, Pt)> = wall_idx
            .iter()
            .map(|&i| wall_centerline_m(&cands[i], scale).unwrap())
            .collect();
        let n = lines.len();
        let mut parent: Vec<usize> = (0..n).collect();
        fn find(parent: &mut [usize], mut i: usize) -> usize {
            while parent[i] != i {
                parent[i] = parent[parent[i]];
                i = parent[i];
            }
            i
        }
        const LINK_M: f64 = 2.5;
        for i in 0..n {
            for j in (i + 1)..n {
                let (a1, a2) = lines[i];
                let (b1, b2) = lines[j];
                if (a1.0.min(a2.0) - b1.0.max(b2.0)).max(b1.0.min(b2.0) - a1.0.max(a2.0)) > LINK_M
                    || (a1.1.min(a2.1) - b1.1.max(b2.1)).max(b1.1.min(b2.1) - a1.1.max(a2.1))
                        > LINK_M
                {
                    continue;
                }
                if seg_seg_dist_m(a1, a2, b1, b2) <= LINK_M {
                    let (ri, rj) = (find(&mut parent, i), find(&mut parent, j));
                    if ri != rj {
                        parent[ri] = rj;
                    }
                }
            }
        }
        let mut clusters: std::collections::BTreeMap<usize, Vec<usize>> =
            std::collections::BTreeMap::new();
        for i in 0..n {
            clusters.entry(find(&mut parent, i)).or_default().push(i);
        }
        let cluster_len =
            |v: &[usize]| -> f64 { v.iter().map(|&i| cands[wall_idx[i]].length_m).sum() };
        if let Some(main) = clusters.values().max_by(|a, b| {
            cluster_len(a)
                .partial_cmp(&cluster_len(b))
                .unwrap_or(std::cmp::Ordering::Equal)
        }) {
            let main_len = cluster_len(main);
            if main_len >= 50.0 {
                let main_set: HashSet<usize> = main.iter().copied().collect();
                for v in clusters.values() {
                    if v.iter().all(|i| main_set.contains(i)) {
                        continue;
                    }
                    let len = cluster_len(v);
                    if len > (0.03 * main_len).max(10.0) {
                        continue;
                    }
                    let mut d_main = f64::INFINITY;
                    for &i in v {
                        for &j in main.iter() {
                            d_main = d_main.min(seg_seg_dist_m(
                                lines[i].0, lines[i].1, lines[j].0, lines[j].1,
                            ));
                        }
                    }
                    if d_main >= 5.0 {
                        for &i in v {
                            isolated.insert(
                                wall_idx[i],
                                format!(
                                    "与平面主体不连通的孤立簇（簇总长{len:.1}m、距主体{d_main:.1}m，疑标高表/示意图线条），默认排除不按墙算量"
                                ),
                            );
                        }
                    }
                }
            }
        }
    }

    for (idx, c) in cands.iter_mut().enumerate() {
        if c.kind != GeoKind::Wall {
            continue;
        }
        let thick_mm = (c.width_m * 1000.0).round() as i64;
        let cat = classify_layer_category(&c.layer);
        let s_ref = is_structural_reference_layer(&c.layer);
        let centerline = wall_centerline_m(c, scale);
        // 与 S-结构墙轮廓平行贴合重合率（采样中心线）
        let s_overlap = if !s_edges.is_empty() && !s_ref && cat == ComponentCategory::Wall {
            centerline.map(|(a, b)| {
                let len = dist(a, b).max(1e-9);
                let dir = ((b.0 - a.0) / len, (b.1 - a.1) / len);
                let n = ((len / 0.2).ceil() as usize).clamp(2, 200);
                let mut hit = 0usize;
                for i in 0..=n {
                    let t = i as f64 / n as f64;
                    let p = (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t);
                    let ok = s_edges.iter().any(|&(e1, e2)| {
                        let el = dist(e1, e2);
                        if el < 0.05 {
                            return false;
                        }
                        let ed = ((e2.0 - e1.0) / el, (e2.1 - e1.1) / el);
                        (dir.0 * ed.0 + dir.1 * ed.1).abs() >= 0.9
                            && point_seg_dist_m(p, e1, e2) <= 0.22
                    });
                    if ok {
                        hit += 1;
                    }
                }
                hit as f64 / (n + 1) as f64
            })
        } else {
            None
        };
        // 厚墙与柱相连（中心线采样距柱 bounds ≤0.35m）
        let near_column = c.width_m >= 0.245
            && !col_bounds.is_empty()
            && centerline
                .map(|(a, b)| {
                    col_bounds.iter().any(|&(x0, y0, x1, y1)| {
                        (0..=20).any(|i| {
                            let t = i as f64 / 20.0;
                            let p = (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t);
                            let dx = (x0.min(x1) - p.0).max(p.0 - x0.max(x1)).max(0.0);
                            let dy = (y0.min(y1) - p.1).max(p.1 - y0.max(y1)).max(0.0);
                            dx.hypot(dy) <= 0.35
                        })
                    })
                })
                .unwrap_or(false);

        // beta.6 核心筒位置理由（仅通用墙层 180–245mm 需要；
        // 砌体名图层在下面分支优先判砌体，不受影响）
        let core_reason = if cat == ComponentCategory::Wall && (0.18..=0.245).contains(&c.width_m) {
            centerline.and_then(|cl| {
                core_context_reason(
                    cl,
                    c.length_m,
                    &shaft_edges,
                    &s_edges,
                    &shaft_texts,
                    &wall_lines,
                    &col_bounds,
                )
            })
        } else {
            None
        };
        let layer_up = c.layer.to_ascii_uppercase();
        let (class, basis, exclusion, cap): (WallMaterialClass, String, Option<String>, f64) =
            if let Some(reason) = non_wall_layer_exclusion(&c.layer) {
                (
                    WallMaterialClass::Unassigned,
                    format!("图层[{}]非墙图层·厚{thick_mm}mm，材质待指认", c.layer),
                    Some(reason),
                    0.45,
                )
            } else if s_ref {
                (
                    WallMaterialClass::ShearWall,
                    format!(
                        "S-结构参照图层[{}]墙轮廓·厚{thick_mm}mm→混凝土剪力墙",
                        c.layer
                    ),
                    Some(
                        "S-结构参照与建筑墙重叠疑重复，默认不勾防双计；确认无建筑墙对应时可勾选按剪力墙计"
                            .into(),
                    ),
                    0.55,
                )
            } else if cat == ComponentCategory::ConcreteWall {
                let shear = ["剪力墙", "核心筒", "筒体"]
                    .iter()
                    .any(|k| c.layer.contains(k))
                    || ["SHEAR", "COREWALL", "RCWALL", "JIANLIQIANG"]
                        .iter()
                        .any(|k| layer_up.contains(k));
                if shear {
                    (
                        WallMaterialClass::ShearWall,
                        format!("剪力墙图层[{}]·厚{thick_mm}mm→混凝土剪力墙", c.layer),
                        None,
                        1.0,
                    )
                } else {
                    (
                        WallMaterialClass::ConcreteWall,
                        format!("混凝土墙图层[{}]·厚{thick_mm}mm→混凝土墙", c.layer),
                        None,
                        1.0,
                    )
                }
            } else if cat == ComponentCategory::Wall {
                let masonry_name = ["砖", "砌体", "砌块", "加气块", "砌筑", "填充墙", "隔墙"]
                    .iter()
                    .any(|k| c.layer.contains(k))
                    || ["BRICK", "MASONRY", "INFILL", "PARTITION"]
                        .iter()
                        .any(|k| layer_up.contains(k));
                if let Some(frac) = s_overlap.filter(|f| *f >= 0.55) {
                    (
                        WallMaterialClass::ShearWall,
                        format!(
                            "建筑墙图层[{}]·厚{thick_mm}mm，与S-结构参照墙轮廓重合{:.0}%→混凝土剪力墙",
                            c.layer,
                            frac * 100.0
                        ),
                        None,
                        1.0,
                    )
                } else if let Some(frac) = s_overlap.filter(|f| *f >= 0.25) {
                    (
                        WallMaterialClass::Unassigned,
                        format!(
                            "建筑墙图层[{}]·厚{thick_mm}mm，与S-结构参照墙轮廓部分重合{:.0}%（段内可能混剪力/砌体）→待指认，不按砌体计",
                            c.layer,
                            frac * 100.0
                        ),
                        None,
                        1.0,
                    )
                } else if masonry_name {
                    (
                        WallMaterialClass::Masonry,
                        format!("砌体墙图层[{}]·厚{thick_mm}mm→砌体", c.layer),
                        None,
                        1.0,
                    )
                } else if let Some(reason) = &core_reason {
                    // beta.6 核心筒 200 墙证据不足 → 待指认，
                    // 依据写明位置理由 + 缺什么证据
                    let missing = if s_edges.is_empty() {
                        "本图幅无S-结构参照轮廓可核对".to_string()
                    } else {
                        format!(
                            "与S-结构参照墙轮廓重合{:.0}%<25%不足以判剪力墙",
                            s_overlap.unwrap_or(0.0) * 100.0
                        )
                    };
                    (
                        WallMaterialClass::Unassigned,
                        format!(
                            "建筑墙图层[{}]·厚{thick_mm}mm，{reason}，但{missing}、图层名无材质证据→待指认，不默认按砌体计，请指认材质（剪力/砌体）后重算",
                            c.layer
                        ),
                        None,
                        1.0,
                    )
                } else if c.width_m <= 0.245 {
                    (
                        WallMaterialClass::Masonry,
                        format!(
                            "建筑墙图层[{}]·厚{thick_mm}mm（100–240mm），无混凝土证据→砌体",
                            c.layer
                        ),
                        None,
                        1.0,
                    )
                } else if near_column {
                    (
                        WallMaterialClass::ShearWall,
                        format!(
                            "建筑墙图层[{}]·厚{thick_mm}mm≥250且与柱相连→混凝土剪力墙",
                            c.layer
                        ),
                        None,
                        1.0,
                    )
                } else {
                    (
                        WallMaterialClass::Unassigned,
                        format!(
                            "建筑墙图层[{}]·厚{thick_mm}mm≥250，无S-轮廓/柱相连证据→待指认，不按砌体计",
                            c.layer
                        ),
                        None,
                        1.0,
                    )
                }
            } else if c.width_m >= 0.245 && near_column {
                (
                    WallMaterialClass::ShearWall,
                    format!(
                        "图层[{}]非墙类·厚{thick_mm}mm≥250且与柱相连→混凝土剪力墙（图层待核对）",
                        c.layer
                    ),
                    None,
                    1.0,
                )
            } else {
                (
                    WallMaterialClass::Unassigned,
                    format!(
                        "图层[{}]为{}类（非墙体层）·厚{thick_mm}mm，证据不足→待指认，不按砌体计",
                        c.layer,
                        cat.label()
                    ),
                    None,
                    1.0,
                )
            };
        c.material_class = class;
        c.material_basis = basis;
        c.exclusion_reason = exclusion;
        c.is_concrete_wall = class.is_concrete();
        if cap < 1.0 {
            c.confidence = c.confidence.min(cap);
        }
        if let Some(reason) = isolated.get(&idx) {
            if c.exclusion_reason.is_none() {
                c.exclusion_reason = Some(reason.clone());
            }
            c.confidence = c.confidence.min(0.45);
        }
    }
}

/// 几何构件识别入口：识别墙/柱/门/窗候选并与图层分类合并去重。
/// 结果按类别（墙、柱、门、窗）再按中心坐标排序，顺序确定。
pub fn detect_geometry_candidates(doc: &CadDocument) -> Vec<GeoCandidate> {
    let prof = std::env::var_os("GCSP_PROFILE").is_some();
    let t0 = std::time::Instant::now();
    let scale = doc_scale(doc);
    let segs = extract_segments(doc, scale);
    let pairs = parallel_pairs(&segs);
    if prof {
        eprintln!(
            "[prof] segs={} pairs={} {:?}",
            segs.len(),
            pairs.len(),
            t0.elapsed()
        );
    }
    let endpoints = EndpointIndex::new(&segs);

    let (windows, window_pairs) = detect_windows(&segs, &pairs, scale);
    let mut cands = windows;
    cands.extend(detect_walls_and_pair_windows(
        &segs,
        &pairs,
        &window_pairs,
        scale,
    ));
    cands.extend(detect_columns_from_lines(&segs, &pairs, &endpoints, scale));
    if prof {
        eprintln!(
            "[prof] windows+walls+cols {:?} cands={}",
            t0.elapsed(),
            cands.len()
        );
    }
    cands.extend(detect_columns_and_rings(doc, scale));
    cands.extend(detect_doors(doc, &segs, &endpoints, scale));
    cands.extend(detect_from_closed_regions(doc, scale));
    cands.extend(detect_from_blocks(doc, scale));
    if prof {
        eprintln!("[prof] all detect {:?} cands={}", t0.elapsed(), cands.len());
    }

    // 图块展开几何识别出的门/窗：从来源图块名补规格编号
    // （M0921 块内弧识别为门时同样带 900×2100 规格，供按规格
    // 计数樘数与扣洞口高）；图块名候选已自带规格，不覆盖。
    for cand in cands.iter_mut() {
        if cand.spec_code.is_none()
            && matches!(cand.kind, GeoKind::Door | GeoKind::Window)
            && let Some(block) = cand.block_instance.and_then(|i| doc.block_instances.get(i))
            && let Some((code, width_mm, height_mm)) = parse_door_window_spec(&block.name)
        {
            cand.spec_code = Some(code);
            cand.spec_width_mm = Some(width_mm);
            cand.spec_height_mm = Some(height_mm);
        }
    }

    let cands: Vec<GeoCandidate> = cands
        .into_iter()
        .filter(|c| candidate_is_plausible(c, scale))
        .collect();
    // 先跨类抑制，再共线合并碎墙段，合并后重新合理性过滤 + 同类去重；
    // 合并段同样跑墙段标注（合并后单段 >60m 也封顶不默认勾选）
    let merged = merge_collinear_walls(suppress_cross_kind(cands, scale), scale);
    if prof {
        eprintln!("[prof] suppress+merge {:?}", t0.elapsed());
    }
    let merged: Vec<GeoCandidate> = merged
        .into_iter()
        .filter(|c| candidate_is_plausible(c, scale))
        .map(|mut c| {
            annotate_wall_candidate(&mut c);
            c
        })
        .collect();
    let mut out = dedupe_candidates(merged, scale);
    // beta.5 材质判定/排除后处理（证据见 classify_wall_materials）
    classify_wall_materials(doc, &mut out, scale);
    out.sort_by(|a, b| {
        a.kind
            .sort_order()
            .cmp(&b.kind.sort_order())
            .then(
                a.center
                    .0
                    .partial_cmp(&b.center.0)
                    .unwrap_or(std::cmp::Ordering::Equal),
            )
            .then(
                a.center
                    .1
                    .partial_cmp(&b.center.1)
                    .unwrap_or(std::cmp::Ordering::Equal),
            )
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BlockInstance, ClosedRegionItem, ImportDiagnostics, LayerStat};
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

    fn make_doc(
        scale: f64,
        primitives: Vec<CadPrimitive>,
        layers: Vec<(&str, Vec<ClosedRegionItem>)>,
        blocks: Vec<BlockInstance>,
    ) -> CadDocument {
        let mut map = BTreeMap::new();
        for (name, regions) in layers {
            map.insert(
                name.to_string(),
                LayerStat {
                    layer_name: name.to_string(),
                    closed_regions: regions,
                    visible: true,
                    ..Default::default()
                },
            );
        }
        CadDocument {
            display_name: "synthetic".into(),
            source_sha256: "test".into(),
            primitives,
            layers: map,
            bounds: (0.0, 0.0, 10000.0, 10000.0),
            view_bounds: None,
            raw_entity_count: 0,
            diagnostics: ImportDiagnostics::default(),
            note: String::new(),
            scale,
            unit_source: Default::default(),
            unit_label: "mm".into(),
            insunits_code: None,
            block_instances: blocks,
            text_items: Vec::new(),
            underlay: None,
        }
    }

    fn of_kind(cands: &[GeoCandidate], kind: GeoKind) -> Vec<&GeoCandidate> {
        cands.iter().filter(|c| c.kind == kind).collect()
    }

    #[test]
    fn wall_parallel_double_line_mm() {
        // 图层名无信息（"0"），纯几何识别：双线间距 240mm、长 3600mm
        let doc = make_doc(
            0.001,
            vec![
                line("0", 0.0, 0.0, 3600.0, 0.0),
                line("0", 0.0, 240.0, 3600.0, 240.0),
            ],
            vec![],
            vec![],
        );
        let cands = detect_geometry_candidates(&doc);
        let walls = of_kind(&cands, GeoKind::Wall);
        assert_eq!(walls.len(), 1, "{cands:?}");
        let w = walls[0];
        assert!((w.length_m - 3.6).abs() < 1e-6, "{}", w.length_m);
        assert!((w.width_m - 0.24).abs() < 1e-6, "{}", w.width_m);
        assert!((w.area_m2 - 3.6 * 0.24).abs() < 1e-6);
        // center/bounds 为图纸原始坐标
        assert!((w.center.0 - 1800.0).abs() < 1e-6 && (w.center.1 - 120.0).abs() < 1e-6);
        assert_eq!(w.bounds, (0.0, 0.0, 3600.0, 240.0));
        assert!(w.confidence > 0.7, "{}", w.confidence);
    }

    #[test]
    fn golden_inner_wall_100mm_recognized_and_volume() {
        // beta.19 金样变体：外墙中心线 8×6m、墙厚 240，内墙居中
        // 墙厚 100（双线 x=3950/4050mm，换算间距 0.099999…m，
        // 旧下限 0.10 会漏判内墙），层高 3.0，南墙一窗 1500、
        // 内墙一门 900（结构同 room_face 金样）。
        // 毛体积 = 外墙 28×3.0×0.24 + 内墙 5.76×3.0×0.10
        //        = 20.16 + 1.728 = 21.888 ≈ 21.89m³；
        // 扣洞口 = 窗 1.5×1.5×0.24 + 门 0.9×2.1×0.10 = 0.729m³，
        // 净墙体积 = 21.888 − 0.729 = 21.159m³。
        let mut prims = Vec::new();
        for y in [-120.0, 120.0] {
            prims.push(line("墙体", 0.0, y, 1000.0, y));
            prims.push(line("墙体", 2500.0, y, 8000.0, y));
        }
        for y in [-80.0, 0.0, 80.0] {
            prims.push(line("门窗", 1000.0, y, 2500.0, y));
        }
        prims.push(line("门窗", 1000.0, -120.0, 1000.0, 120.0));
        prims.push(line("门窗", 2500.0, -120.0, 2500.0, 120.0));
        for y in [5880.0, 6120.0] {
            prims.push(line("墙体", 0.0, y, 8000.0, y));
        }
        for x in [-120.0, 120.0] {
            prims.push(line("墙体", x, 0.0, x, 6000.0));
        }
        for x in [7880.0, 8120.0] {
            prims.push(line("墙体", x, 0.0, x, 6000.0));
        }
        // 内墙厚 100：x=3950/4050，门洞 y=2550..3450
        for x in [3950.0, 4050.0] {
            prims.push(line("墙体", x, 120.0, x, 2550.0));
            prims.push(line("墙体", x, 3450.0, x, 5880.0));
        }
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

        let doc = make_doc(
            0.001,
            prims,
            vec![("墙体", vec![]), ("门窗", vec![])],
            vec![],
        );
        let cands = detect_geometry_candidates(&doc);
        let walls: Vec<_> = of_kind(&cands, GeoKind::Wall)
            .into_iter()
            .cloned()
            .collect();
        let openings: Vec<_> = cands
            .iter()
            .filter(|c| matches!(c.kind, GeoKind::Door | GeoKind::Window))
            .cloned()
            .collect();
        assert_eq!(of_kind(&cands, GeoKind::Door).len(), 1, "{cands:?}");
        assert_eq!(of_kind(&cands, GeoKind::Window).len(), 1, "{cands:?}");
        // 100 厚内墙必须被识别（两段门洞两侧墙段）
        assert!(
            walls.iter().any(|w| (w.width_m - 0.10).abs() < 0.005),
            "100 内墙未识别: {cands:?}"
        );

        let net = crate::wall_network::build_wall_network(&doc, &walls, &openings, &[], 3.0);
        assert!(
            (net.total_centerline_m - 33.76).abs() < 0.01,
            "中心线合计 {} != 33.76，by_thickness={:?}",
            net.total_centerline_m,
            net.by_thickness
        );
        let gross: f64 = net.by_thickness.iter().map(|(t, l)| t * l * 3.0).sum();
        assert!(
            (gross - 21.888).abs() < 0.01,
            "毛体积 {gross} != 21.888（≈21.89），by_thickness={:?}",
            net.by_thickness
        );
        assert!(
            (net.opening_deduction_m3 - 0.729).abs() < 1e-6,
            "洞口扣减 {} != 0.729",
            net.opening_deduction_m3
        );
        let volume = gross - net.opening_deduction_m3 - net.column_overlap_deduction_m3;
        assert!(
            (volume - 21.159).abs() < 0.01,
            "净墙体积 {volume} != 21.159"
        );
    }

    #[test]
    fn wall_rejects_wide_spacing_and_short_overlap() {
        // 间距 600mm 超出墙厚范围
        let doc = make_doc(
            0.001,
            vec![
                line("0", 0.0, 0.0, 3600.0, 0.0),
                line("0", 0.0, 600.0, 3600.0, 600.0),
            ],
            vec![],
            vec![],
        );
        assert!(of_kind(&detect_geometry_candidates(&doc), GeoKind::Wall).is_empty());
        // 间距合格但重叠仅 400mm < 0.6m 阈值
        let doc = make_doc(
            0.001,
            vec![
                line("0", 0.0, 0.0, 2000.0, 0.0),
                line("0", 1600.0, 240.0, 3600.0, 240.0),
            ],
            vec![],
            vec![],
        );
        assert!(of_kind(&detect_geometry_candidates(&doc), GeoKind::Wall).is_empty());
    }

    #[test]
    fn wall_meter_scale_drawing() {
        // 米制图纸 scale=1：同样的几何，length_m 不变，center 为米坐标
        let doc = make_doc(
            1.0,
            vec![
                line("0", 0.0, 0.0, 3.6, 0.0),
                line("0", 0.0, 0.24, 3.6, 0.24),
            ],
            vec![],
            vec![],
        );
        let cands = detect_geometry_candidates(&doc);
        let walls = of_kind(&cands, GeoKind::Wall);
        assert_eq!(walls.len(), 1, "{cands:?}");
        assert!((walls[0].length_m - 3.6).abs() < 1e-9);
        assert!((walls[0].center.1 - 0.12).abs() < 1e-9);
    }

    #[test]
    fn column_closed_rectangle_polyline() {
        let doc = make_doc(
            0.001,
            vec![CadPrimitive::Polyline {
                layer: "0".into(),
                pts: vec![
                    (1000.0, 1000.0),
                    (1400.0, 1000.0),
                    (1400.0, 1400.0),
                    (1000.0, 1400.0),
                ],
                closed: true,
                color_idx: 7,
                block_instance: None,
            }],
            vec![],
            vec![],
        );
        let cands = detect_geometry_candidates(&doc);
        let cols = of_kind(&cands, GeoKind::Column);
        assert_eq!(cols.len(), 1, "{cands:?}");
        assert!((cols[0].length_m - 0.4).abs() < 1e-6);
        assert!((cols[0].width_m - 0.4).abs() < 1e-6);
        assert!((cols[0].area_m2 - 0.16).abs() < 1e-6);
        assert!((cols[0].center.0 - 1200.0).abs() < 1e-6);
        // 柱边双线不应再报墙
        assert!(of_kind(&cands, GeoKind::Wall).is_empty(), "{cands:?}");
    }

    #[test]
    fn column_rectangle_from_four_lines() {
        let doc = make_doc(
            0.001,
            vec![
                line("0", 0.0, 0.0, 500.0, 0.0),
                line("0", 500.0, 0.0, 500.0, 500.0),
                line("0", 500.0, 500.0, 0.0, 500.0),
                line("0", 0.0, 500.0, 0.0, 0.0),
            ],
            vec![],
            vec![],
        );
        let cands = detect_geometry_candidates(&doc);
        let cols = of_kind(&cands, GeoKind::Column);
        assert_eq!(cols.len(), 1, "{cands:?}");
        assert!((cols[0].area_m2 - 0.25).abs() < 1e-6);
    }

    #[test]
    fn door_arc_with_leaf() {
        let doc = make_doc(
            0.001,
            vec![
                CadPrimitive::Arc {
                    layer: "0".into(),
                    cx: 0.0,
                    cy: 0.0,
                    r: 900.0,
                    start_deg: 0.0,
                    end_deg: 90.0,
                    color_idx: 7,
                    block_instance: None,
                },
                line("0", 0.0, 0.0, 900.0, 0.0), // 门扇，连在弧心
            ],
            vec![],
            vec![],
        );
        let cands = detect_geometry_candidates(&doc);
        let doors = of_kind(&cands, GeoKind::Door);
        assert_eq!(doors.len(), 1, "{cands:?}");
        assert!((doors[0].length_m - 0.9).abs() < 1e-6);
        assert_eq!(doors[0].center, (0.0, 0.0)); // 门铰
        assert!(doors[0].confidence > 0.8, "{}", doors[0].confidence);
    }

    #[test]
    fn door_arc_without_leaf_rejected() {
        let doc = make_doc(
            0.001,
            vec![CadPrimitive::Arc {
                layer: "0".into(),
                cx: 0.0,
                cy: 0.0,
                r: 900.0,
                start_deg: 0.0,
                end_deg: 90.0,
                color_idx: 7,
                block_instance: None,
            }],
            vec![],
            vec![],
        );
        assert!(of_kind(&detect_geometry_candidates(&doc), GeoKind::Door).is_empty());
    }

    #[test]
    fn window_parallel_short_lines() {
        // 4 条平行短线：长 1500mm，偏移 0/80/160/240mm
        let prims: Vec<_> = [0.0, 80.0, 160.0, 240.0]
            .iter()
            .map(|&y| line("0", 0.0, y, 1500.0, y))
            .collect();
        let doc = make_doc(0.001, prims, vec![], vec![]);
        let cands = detect_geometry_candidates(&doc);
        let wins = of_kind(&cands, GeoKind::Window);
        assert_eq!(wins.len(), 1, "{cands:?}");
        assert!((wins[0].length_m - 1.5).abs() < 1e-6);
        assert!((wins[0].width_m - 0.24).abs() < 1e-6);
        // 窗框线对不应再报墙
        assert!(of_kind(&cands, GeoKind::Wall).is_empty(), "{cands:?}");
    }

    #[test]
    fn layer_category_boosts_confidence() {
        let prims = |layer: &str| {
            vec![
                line(layer, 0.0, 0.0, 3600.0, 0.0),
                line(layer, 0.0, 240.0, 3600.0, 240.0),
            ]
        };
        let plain = detect_geometry_candidates(&make_doc(0.001, prims("0"), vec![], vec![]));
        let layered = detect_geometry_candidates(&make_doc(0.001, prims("A-WALL"), vec![], vec![]));
        let (p, l) = (
            of_kind(&plain, GeoKind::Wall)[0],
            of_kind(&layered, GeoKind::Wall)[0],
        );
        assert!(
            l.confidence > p.confidence,
            "{} vs {}",
            l.confidence,
            p.confidence
        );
        assert_eq!(l.layer, "A-WALL");
        assert!(l.label.contains("图层吻合"), "{}", l.label);
    }

    #[test]
    fn column_polyline_and_region_deduped() {
        // 同一根柱同时来自闭合多段线与 ClosedRegionItem，合并后只剩一个
        let region = ClosedRegionItem::new(
            "S-COLUMN".into(),
            400.0 * 400.0,
            1600.0,
            (1200.0, 1200.0),
            (1000.0, 1000.0, 1400.0, 1400.0),
        );
        let doc = make_doc(
            0.001,
            vec![CadPrimitive::Polyline {
                layer: "S-COLUMN".into(),
                pts: vec![
                    (1000.0, 1000.0),
                    (1400.0, 1000.0),
                    (1400.0, 1400.0),
                    (1000.0, 1400.0),
                ],
                closed: true,
                color_idx: 7,
                block_instance: None,
            }],
            vec![("S-COLUMN", vec![region])],
            vec![],
        );
        let cands = detect_geometry_candidates(&doc);
        let cols = of_kind(&cands, GeoKind::Column);
        assert_eq!(cols.len(), 1, "{cands:?}");
        assert!(cols[0].confidence > 0.9, "{}", cols[0].confidence);
    }

    #[test]
    fn door_block_merges_with_geometry_door() {
        let blocks = vec![BlockInstance {
            layer: "DOOR".into(),
            name: "DOOR_900".into(),
            x: 0.0,
            y: 0.0,
            parent_instance: None,
            depth: 1,
        }];
        // 只有图块：生成低置信门候选，名义宽 0.9m
        let doc = make_doc(0.001, vec![], vec![], blocks.clone());
        let cands = detect_geometry_candidates(&doc);
        let doors = of_kind(&cands, GeoKind::Door);
        assert_eq!(doors.len(), 1, "{cands:?}");
        assert!((doors[0].length_m - 0.9).abs() < 1e-6);
        // 图块 + 几何门同位置：去重为一个，保留置信度高的几何候选
        let doc = make_doc(
            0.001,
            vec![
                CadPrimitive::Arc {
                    layer: "DOOR".into(),
                    cx: 0.0,
                    cy: 0.0,
                    r: 900.0,
                    start_deg: 0.0,
                    end_deg: 90.0,
                    color_idx: 7,
                    block_instance: None,
                },
                line("DOOR", 0.0, 0.0, 900.0, 0.0),
            ],
            vec![],
            blocks,
        );
        let cands = detect_geometry_candidates(&doc);
        let doors = of_kind(&cands, GeoKind::Door);
        assert_eq!(doors.len(), 1, "{cands:?}");
        assert!(doors[0].label.contains("弧+门扇"), "{}", doors[0].label);
    }

    fn cand(kind: GeoKind, conf: f64, center: Pt, bounds: (f64, f64, f64, f64)) -> GeoCandidate {
        GeoCandidate {
            kind,
            confidence: conf,
            center,
            bounds,
            length_m: 1.0,
            area_m2: 0.0,
            width_m: 0.2,
            label: String::new(),
            layer: "0".into(),
            block_instance: None,
            is_block_name_candidate: false,
            endpoints: None,
            spec_code: None,
            spec_width_mm: None,
            spec_height_mm: None,
            is_concrete_wall: false,
            ..Default::default()
        }
    }

    #[test]
    fn nearest_geo_candidate_picking_beta32() {
        // endpoints 线段距离：长墙点击远离中心处仍就近命中，
        // 不被中心距误导（墙中心 x=5000，点击 x=100）
        let mut wall = cand(
            GeoKind::Wall,
            0.9,
            (5000.0, 0.0),
            (0.0, -120.0, 10000.0, 120.0),
        );
        wall.endpoints = Some(((0.0, 0.0), (10000.0, 0.0)));
        let door = cand(
            GeoKind::Door,
            0.9,
            (100.0, 500.0),
            (0.0, 400.0, 200.0, 600.0),
        );
        let cands = vec![door.clone(), wall.clone()];
        assert_eq!(nearest_geo_candidate(&cands, 100.0, 50.0, 1000.0), Some(1));
        // 投影钳制段内：段外延长线方向距离按端点算（300），含界命中
        let mut short_wall = wall.clone();
        short_wall.endpoints = Some(((0.0, 0.0), (1000.0, 0.0)));
        assert_eq!(
            nearest_geo_candidate(&[short_wall.clone()], 1300.0, 0.0, 299.0),
            None
        );
        assert_eq!(
            nearest_geo_candidate(&[short_wall], 1300.0, 0.0, 300.0),
            Some(0)
        );
        // 退化 endpoints（两端同点）按点距
        let mut point_wall = wall.clone();
        point_wall.endpoints = Some(((100.0, 100.0), (100.0, 100.0)));
        assert_eq!(
            nearest_geo_candidate(&[point_wall], 100.0, 180.0, 80.0),
            Some(0)
        );

        // 无 endpoints：bounds 距离（框内 0、反转 bounds 归一），
        // 明显更近的柱胜过较远的墙
        let col = cand(
            GeoKind::Column,
            0.9,
            (200.0, 200.0),
            (400.0, 400.0, 0.0, 0.0),
        );
        let mut far_wall = wall.clone();
        far_wall.endpoints = Some(((0.0, 1000.0), (10000.0, 1000.0)));
        assert_eq!(
            nearest_geo_candidate(&[far_wall, col.clone()], 10.0, 10.0, 500.0),
            Some(1)
        );
        // bounds 退化为一点（旧数据）改用 center 距离，不按原点算
        let old = cand(GeoKind::Door, 0.9, (1000.0, 0.0), (0.0, 0.0, 0.0, 0.0));
        assert_eq!(nearest_geo_candidate(&[old], 1100.0, 0.0, 100.0), Some(0));

        // 同距墙优先：门在前、墙在后，线段同距仍拾墙；反序亦拾墙
        let mut door_seg = door.clone();
        door_seg.endpoints = Some(((0.0, 100.0), (1000.0, 100.0)));
        door_seg.center = (500.0, 100.0);
        let mut wall_seg = wall.clone();
        wall_seg.endpoints = Some(((0.0, 100.0), (1000.0, 100.0)));
        wall_seg.center = (500.0, 100.0);
        assert_eq!(
            nearest_geo_candidate(&[door_seg.clone(), wall_seg.clone()], 500.0, 150.0, 100.0),
            Some(1)
        );
        assert_eq!(
            nearest_geo_candidate(&[wall_seg, door_seg], 500.0, 150.0, 100.0),
            Some(0)
        );
        // 同距 bounds 皆含点击点（距离同为 0）：墙优先于柱
        let wall_box = cand(GeoKind::Wall, 0.9, (200.0, 200.0), (0.0, 0.0, 400.0, 400.0));
        assert_eq!(
            nearest_geo_candidate(&[col.clone(), wall_box], 200.0, 200.0, 10.0),
            Some(1)
        );
        // 同类同距：中心近者优先，再同则下标小者
        let col_far_center = cand(
            GeoKind::Column,
            0.9,
            (390.0, 390.0),
            (0.0, 0.0, 400.0, 400.0),
        );
        assert_eq!(
            nearest_geo_candidate(&[col_far_center, col.clone()], 200.0, 200.0, 10.0),
            Some(1)
        );
        assert_eq!(
            nearest_geo_candidate(&[col.clone(), col], 200.0, 200.0, 10.0),
            Some(0)
        );

        // 空/超距/负容差/非有限坐标与候选
        assert_eq!(nearest_geo_candidate(&[], 0.0, 0.0, 100.0), None);
        assert_eq!(
            nearest_geo_candidate(&[wall.clone()], 100.0, 5000.0, 100.0),
            None
        );
        assert_eq!(nearest_geo_candidate(&[wall.clone()], 0.0, 0.0, -1.0), None);
        assert_eq!(
            nearest_geo_candidate(&[wall.clone()], f64::NAN, 0.0, 100.0),
            None
        );
        let mut nan_cand = wall.clone();
        nan_cand.endpoints = Some(((f64::NAN, 0.0), (f64::NAN, 0.0)));
        nan_cand.bounds = (f64::NAN, f64::NAN, f64::NAN, f64::NAN);
        nan_cand.center = (f64::NAN, f64::NAN);
        assert_eq!(
            nearest_geo_candidate(&[nan_cand, wall], 100.0, 10.0, 100.0),
            Some(1)
        );
    }

    #[test]
    fn dedupe_by_center_distance_and_iou() {
        // 中心距 200mm < 0.3m：保留置信度高者
        let out = dedupe_candidates(
            vec![
                cand(GeoKind::Wall, 0.7, (0.0, 0.0), (0.0, 0.0, 100.0, 100.0)),
                cand(
                    GeoKind::Wall,
                    0.9,
                    (200.0, 0.0),
                    (5000.0, 0.0, 5100.0, 100.0),
                ),
            ],
            0.001,
        );
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].confidence, 0.9);
        // 中心距远但 bounds IoU > 0.5：同样去重
        let out = dedupe_candidates(
            vec![
                cand(GeoKind::Column, 0.8, (0.0, 0.0), (0.0, 0.0, 1000.0, 1000.0)),
                cand(
                    GeoKind::Column,
                    0.6,
                    (5000.0, 5000.0),
                    (100.0, 100.0, 1100.0, 1100.0),
                ),
            ],
            0.001,
        );
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].confidence, 0.8);
        // 中心距 400mm 且 IoU 低：两个都保留；不同类别互不去重
        let out = dedupe_candidates(
            vec![
                cand(GeoKind::Wall, 0.7, (0.0, 0.0), (0.0, 0.0, 100.0, 100.0)),
                cand(
                    GeoKind::Wall,
                    0.9,
                    (400.0, 0.0),
                    (5000.0, 0.0, 5100.0, 100.0),
                ),
                cand(GeoKind::Door, 0.5, (0.0, 0.0), (0.0, 0.0, 100.0, 100.0)),
            ],
            0.001,
        );
        assert_eq!(out.len(), 3);
    }

    #[test]
    fn confidence_band_boundaries() {
        assert_eq!(confidence_band(0.98), "高");
        assert_eq!(confidence_band(0.8), "高");
        assert_eq!(confidence_band(0.799), "中");
        assert_eq!(confidence_band(0.6), "中");
        assert_eq!(confidence_band(0.599), "低");
        assert_eq!(confidence_band(0.0), "低");
    }

    #[test]
    fn plausible_filter_noise_and_oversize() {
        // 置信度 <0.35 噪声剔除，=0.35 保留
        assert!(!candidate_is_plausible(
            &cand(GeoKind::Wall, 0.34, (0.0, 0.0), (0.0, 0.0, 100.0, 100.0)),
            0.001
        ));
        assert!(candidate_is_plausible(
            &cand(GeoKind::Wall, 0.35, (0.0, 0.0), (0.0, 0.0, 100.0, 100.0)),
            0.001
        ));
        // 墙长 >200m 剔除
        let mut w = cand(GeoKind::Wall, 0.9, (0.0, 0.0), (0.0, 0.0, 100.0, 100.0));
        w.length_m = 250.0;
        assert!(!candidate_is_plausible(&w, 0.001));
        w.length_m = 200.0;
        assert!(candidate_is_plausible(&w, 0.001));
        // 柱面积 >1000m² 剔除（area_m2 与 bounds 面积任一超限）
        let mut col = cand(GeoKind::Column, 0.9, (0.0, 0.0), (0.0, 0.0, 400.0, 400.0));
        col.area_m2 = 1600.0;
        assert!(!candidate_is_plausible(&col, 0.001));
        col.area_m2 = 0.16;
        col.bounds = (0.0, 0.0, 40000.0, 40000.0); // bounds 40m×40m=1600m²
        assert!(!candidate_is_plausible(&col, 0.001));
        // 门窗同理；正常尺寸保留
        let mut win = cand(GeoKind::Window, 0.9, (0.0, 0.0), (0.0, 0.0, 1500.0, 240.0));
        win.area_m2 = 0.36;
        assert!(candidate_is_plausible(&win, 0.001));
        win.area_m2 = 1000.1;
        assert!(!candidate_is_plausible(&win, 0.001));
    }

    #[test]
    fn detect_filters_overlong_wall() {
        // 300m 长双线（间距 240mm）：几何上像墙，但单段墙长超限应被抑制
        let doc = make_doc(
            0.001,
            vec![
                line("0", 0.0, 0.0, 300_000.0, 0.0),
                line("0", 0.0, 240.0, 300_000.0, 240.0),
            ],
            vec![],
            vec![],
        );
        assert!(
            of_kind(&detect_geometry_candidates(&doc), GeoKind::Wall).is_empty(),
            "超长墙候选应被过滤"
        );
    }

    /// 水平/竖直墙段候选（bounds 为 mm 原始坐标，厚 240mm）
    fn wall_piece(bounds: (f64, f64, f64, f64), conf: f64) -> GeoCandidate {
        let length_m = ((bounds.2 - bounds.0).abs().max((bounds.3 - bounds.1).abs())) / 1000.0;
        GeoCandidate {
            kind: GeoKind::Wall,
            confidence: conf,
            center: ((bounds.0 + bounds.2) / 2.0, (bounds.1 + bounds.3) / 2.0),
            bounds,
            length_m,
            area_m2: length_m * 0.24,
            width_m: 0.24,
            label: "墙体·平行双线".into(),
            layer: "0".into(),
            block_instance: None,
            is_block_name_candidate: false,
            endpoints: None,
            spec_code: None,
            spec_width_mm: None,
            spec_height_mm: None,
            is_concrete_wall: false,
            ..Default::default()
        }
    }

    #[test]
    fn merge_collinear_wall_fragments_into_one() {
        // 一面长墙被切成 5 小块（块间间隙 50mm、部分重叠），应合并为 1 条
        let pieces = vec![
            wall_piece((0.0, 0.0, 1200.0, 240.0), 0.90),
            wall_piece((1250.0, 0.0, 2450.0, 240.0), 0.80),
            wall_piece((2400.0, 0.0, 3600.0, 240.0), 0.85), // 与上一块重叠
            wall_piece((3650.0, 0.0, 4850.0, 240.0), 0.75),
            wall_piece((4900.0, 0.0, 6100.0, 240.0), 0.88),
        ];
        let out = merge_collinear_walls(pieces, 0.001);
        assert_eq!(out.len(), 1, "{out:?}");
        let w = &out[0];
        // 长度取并集跨度 0–6.1m，中心为跨度中点
        assert!((w.length_m - 6.1).abs() < 1e-9, "{}", w.length_m);
        assert!((w.center.0 - 3050.0).abs() < 1e-9 && (w.center.1 - 120.0).abs() < 1e-9);
        assert_eq!(w.bounds, (0.0, 0.0, 6100.0, 240.0));
        assert!((w.width_m - 0.24).abs() < 1e-9);
        assert!((w.area_m2 - 6.1 * 0.24).abs() < 1e-9);
        // 置信度长度加权，落在各段置信度区间内
        assert!((0.75..=0.90).contains(&w.confidence), "{}", w.confidence);
        assert!(w.label.contains("合并5段"), "{}", w.label);
    }

    #[test]
    fn merge_walls_segmented_double_line_end_to_end() {
        // 双线墙被打断成 3 段（段间 100mm 缝）：识别入口应只报 1 条长墙
        let mut prims = Vec::new();
        for x0 in [0.0, 1900.0, 3800.0] {
            prims.push(line("0", x0, 0.0, x0 + 1800.0, 0.0));
            prims.push(line("0", x0, 240.0, x0 + 1800.0, 240.0));
        }
        let doc = make_doc(0.001, prims, vec![], vec![]);
        let cands = detect_geometry_candidates(&doc);
        let walls = of_kind(&cands, GeoKind::Wall);
        assert_eq!(walls.len(), 1, "{cands:?}");
        assert!(
            (walls[0].length_m - 5.6).abs() < 1e-6,
            "{}",
            walls[0].length_m
        );
    }

    #[test]
    fn parallel_double_walls_do_not_merge() {
        // 两面平行墙中心距 360mm > 墙厚 240mm（净距 120mm）：不合并
        let out = merge_collinear_walls(
            vec![
                wall_piece((0.0, 0.0, 3600.0, 240.0), 0.9),
                wall_piece((0.0, 360.0, 3600.0, 600.0), 0.9),
            ],
            0.001,
        );
        assert_eq!(out.len(), 2, "{out:?}");
    }

    #[test]
    fn perpendicular_walls_do_not_merge() {
        // 横墙 + 竖墙在端部相接（L 形转角）：方向不同，不合并
        let out = merge_collinear_walls(
            vec![
                wall_piece((0.0, 0.0, 3600.0, 240.0), 0.9),
                wall_piece((3360.0, 0.0, 3600.0, 3000.0), 0.9),
            ],
            0.001,
        );
        assert_eq!(out.len(), 2, "{out:?}");
        // 竖墙自身的碎段则应合并
        let out = merge_collinear_walls(
            vec![
                wall_piece((0.0, 0.0, 240.0, 1500.0), 0.9),
                wall_piece((0.0, 1550.0, 240.0, 3050.0), 0.8),
            ],
            0.001,
        );
        assert_eq!(out.len(), 1, "{out:?}");
        assert!((out[0].length_m - 3.05).abs() < 1e-9);
    }

    #[test]
    fn collinear_walls_with_door_gap_do_not_merge() {
        // 共线但间隙 900mm（门洞）：不合并，保留两段
        let out = merge_collinear_walls(
            vec![
                wall_piece((0.0, 0.0, 2000.0, 240.0), 0.9),
                wall_piece((2900.0, 0.0, 4900.0, 240.0), 0.9),
            ],
            0.001,
        );
        assert_eq!(out.len(), 2, "{out:?}");
    }

    // ---------- 评审步骤4：墙配对/置信度/柱图层规则 ----------

    #[test]
    fn stair_equidistant_lines_not_walls() {
        // 10 级楼梯踏步线：11 条平行线、间距 300mm（恰为常用墙厚，
        // 排除靠墙厚蒙混）、长 1100mm，未知图层。等距线组不判墙，
        // 外侧对也被中间线阻断，墙长不应被楼梯污染。
        let prims: Vec<_> = (0..=10)
            .map(|k| line("0", 0.0, k as f64 * 300.0, 1100.0, k as f64 * 300.0))
            .collect();
        let cands = detect_geometry_candidates(&make_doc(0.001, prims, vec![], vec![]));
        assert!(of_kind(&cands, GeoKind::Wall).is_empty(), "{cands:?}");
        // 楼梯图层同理
        let prims: Vec<_> = (0..=10)
            .map(|k| line("楼梯", 0.0, k as f64 * 280.0, 1100.0, k as f64 * 280.0))
            .collect();
        let cands = detect_geometry_candidates(&make_doc(0.001, prims, vec![], vec![]));
        assert!(
            of_kind(&cands, GeoKind::Wall)
                .iter()
                .all(|w| w.confidence < DEFAULT_CHECK_CONFIDENCE),
            "{cands:?}"
        );
    }

    #[test]
    fn between_line_blocks_outer_pair() {
        // 三条等距长线（间距 120mm）：相邻对属等距线组、外侧对
        // （间距 240mm）被中间线阻断，均不判墙
        let prims: Vec<_> = [0.0, 120.0, 240.0]
            .iter()
            .map(|&y| line("0", 0.0, y, 3600.0, y))
            .collect();
        let cands = detect_geometry_candidates(&make_doc(0.001, prims, vec![], vec![]));
        assert!(of_kind(&cands, GeoKind::Wall).is_empty(), "{cands:?}");
    }

    #[test]
    fn furniture_parallel_lines_not_default_checked() {
        // 家具图层平行双线（间距 240mm 常用墙厚、长 1800mm）：
        // 候选保留供核对，但置信度在默认勾选线下
        let doc = make_doc(
            0.001,
            vec![
                line("家具", 0.0, 0.0, 1800.0, 0.0),
                line("家具", 0.0, 240.0, 1800.0, 240.0),
            ],
            vec![],
            vec![],
        );
        let cands = detect_geometry_candidates(&doc);
        let walls = of_kind(&cands, GeoKind::Wall);
        assert_eq!(walls.len(), 1, "{cands:?}");
        assert!(
            walls[0].confidence < DEFAULT_CHECK_CONFIDENCE,
            "{}",
            walls[0].confidence
        );
    }

    #[test]
    fn segment_interval_single_use_greedy() {
        // 中间线 A 两侧各有一条平行线：A-B 间距 240 长重叠、
        // A-C 间距 180 短重叠，两候选争用 A 的同一区间，
        // 贪心只保留质量高者（A-B），不重复配对
        let doc = make_doc(
            0.001,
            vec![
                line("0", 0.0, 0.0, 3600.0, 0.0),       // A
                line("0", 0.0, 240.0, 3600.0, 240.0),   // B
                line("0", 0.0, -180.0, 2000.0, -180.0), // C
            ],
            vec![],
            vec![],
        );
        let cands = detect_geometry_candidates(&doc);
        let walls = of_kind(&cands, GeoKind::Wall);
        assert_eq!(walls.len(), 1, "{cands:?}");
        assert!(
            (walls[0].width_m - 0.24).abs() < 1e-6,
            "{}",
            walls[0].width_m
        );
        // 不重叠区间可复用：长线 A 对侧两段碎线逐段配对后合并为长墙
        let doc = make_doc(
            0.001,
            vec![
                line("0", 0.0, 0.0, 7200.0, 0.0),
                line("0", 0.0, 240.0, 3600.0, 240.0),
                line("0", 3600.0, 240.0, 7200.0, 240.0),
            ],
            vec![],
            vec![],
        );
        let cands = detect_geometry_candidates(&doc);
        let walls = of_kind(&cands, GeoKind::Wall);
        assert_eq!(walls.len(), 1, "{cands:?}");
        assert!(
            (walls[0].length_m - 7.2).abs() < 1e-6,
            "{}",
            walls[0].length_m
        );
    }

    #[test]
    fn non_common_thickness_not_default_checked() {
        // 常用墙厚容差 ±15mm：255mm 在容差内，150mm 在容差外
        assert!(is_common_wall_thickness(0.255));
        assert!(is_common_wall_thickness(0.240));
        assert!(!is_common_wall_thickness(0.150));
        assert!(!is_common_wall_thickness(0.330));
        // beta.18 政策反转（真图纸无砌体 m³）：150mm 厚在墙图层上
        // 默认勾选（图层即证据），未知图层仍不默认勾选（候选保留）
        for (layer, checked) in [("A-WALL", true), ("0", false)] {
            let doc = make_doc(
                0.001,
                vec![
                    line(layer, 0.0, 0.0, 3600.0, 0.0),
                    line(layer, 0.0, 150.0, 3600.0, 150.0),
                ],
                vec![],
                vec![],
            );
            let cands = detect_geometry_candidates(&doc);
            let walls = of_kind(&cands, GeoKind::Wall);
            assert_eq!(walls.len(), 1, "{layer}: {cands:?}");
            assert_eq!(
                walls[0].confidence >= DEFAULT_CHECK_CONFIDENCE,
                checked,
                "{layer}: {}",
                walls[0].confidence
            );
        }
    }

    #[test]
    fn wall_thickness_snap_30mm_and_label_note() {
        // 分组归并 ≤30mm：270→250、320→300、220 等距取小→200；
        // 335 远离常用厚保留原厚（厘米归整 0.34）
        assert_eq!(snap_wall_thickness_m(0.27), 0.25);
        assert_eq!(snap_wall_thickness_m(0.32), 0.30);
        assert_eq!(snap_wall_thickness_m(0.22), 0.20);
        assert_eq!(snap_wall_thickness_m(0.24), 0.24);
        assert!((snap_wall_thickness_m(0.335) - 0.34).abs() < 1e-9);
        // 候选标签标归并待核对（墙图层 270 双线）
        let doc = make_doc(
            0.001,
            vec![
                line("A-WALL", 0.0, 0.0, 3600.0, 0.0),
                line("A-WALL", 0.0, 270.0, 3600.0, 270.0),
            ],
            vec![],
            vec![],
        );
        let cands = detect_geometry_candidates(&doc);
        let walls = of_kind(&cands, GeoKind::Wall);
        assert_eq!(walls.len(), 1, "{cands:?}");
        assert!(
            walls[0].label.contains("墙厚270mm归并250mm待核对"),
            "{}",
            walls[0].label
        );
    }

    #[test]
    fn long_wall_segment_not_default_checked() {
        // 单段 70m 双线（墙图层、常用墙厚）：疑轴线/图框长线，
        // 候选保留但置信封顶 <0.60 不默认勾选，标签明示
        let doc = make_doc(
            0.001,
            vec![
                line("A-WALL", 0.0, 0.0, 70000.0, 0.0),
                line("A-WALL", 0.0, 240.0, 70000.0, 240.0),
            ],
            vec![],
            vec![],
        );
        let cands = detect_geometry_candidates(&doc);
        let walls = of_kind(&cands, GeoKind::Wall);
        assert_eq!(walls.len(), 1, "{cands:?}");
        assert!((walls[0].length_m - 70.0).abs() < 1e-6);
        assert!(
            walls[0].confidence < DEFAULT_CHECK_CONFIDENCE,
            "{}",
            walls[0].confidence
        );
        assert!(walls[0].label.contains("超长段"), "{}", walls[0].label);
        assert!(
            walls[0].label.contains("疑轴线/图框长线"),
            "{}",
            walls[0].label
        );

        // 恰 60m 不封顶（>60 才疑长线），墙图层常用厚正常默认勾选
        let doc = make_doc(
            0.001,
            vec![
                line("A-WALL", 0.0, 0.0, 60000.0, 0.0),
                line("A-WALL", 0.0, 240.0, 60000.0, 240.0),
            ],
            vec![],
            vec![],
        );
        let cands = detect_geometry_candidates(&doc);
        let walls = of_kind(&cands, GeoKind::Wall);
        assert_eq!(walls.len(), 1, "{cands:?}");
        assert!(
            walls[0].confidence >= DEFAULT_CHECK_CONFIDENCE,
            "{}",
            walls[0].confidence
        );
        assert!(!walls[0].label.contains("超长段"), "{}", walls[0].label);
    }

    #[test]
    fn axis_and_frame_layers_not_walls() {
        // 轴线/图框层双线（间距恰墙厚）不判墙：中文/天正/英文命名
        for layer in [
            "轴线",
            "定位轴线",
            "图框",
            "边框线",
            "A-AXIS",
            "GRID",
            "DOTE",
            "BORDER",
            "TITLEBLOCK",
        ] {
            assert!(is_axis_or_frame_layer(layer), "{layer}");
            let doc = make_doc(
                0.001,
                vec![
                    line(layer, 0.0, 0.0, 8000.0, 0.0),
                    line(layer, 0.0, 240.0, 8000.0, 240.0),
                ],
                vec![],
                vec![],
            );
            let cands = detect_geometry_candidates(&doc);
            assert!(
                of_kind(&cands, GeoKind::Wall).is_empty(),
                "{layer}: {cands:?}"
            );
        }
        // 墙层不受影响
        assert!(!is_axis_or_frame_layer("A-WALL"));
        assert!(!is_axis_or_frame_layer("墙体"));
    }

    #[test]
    fn furniture_rectangle_not_column_unknown_layer_not_checked() {
        // 家具图层 1.2×0.6 桌子（闭合多段线）：不判柱
        let table = |layer: &str| CadPrimitive::Polyline {
            layer: layer.into(),
            pts: vec![(0.0, 0.0), (1200.0, 0.0), (1200.0, 600.0), (0.0, 600.0)],
            closed: true,
            color_idx: 7,
            block_instance: None,
        };
        let cands =
            detect_geometry_candidates(&make_doc(0.001, vec![table("家具")], vec![], vec![]));
        assert!(of_kind(&cands, GeoKind::Column).is_empty(), "{cands:?}");
        // 家具图层四条直线围成的矩形：同样不判柱
        let doc = make_doc(
            0.001,
            vec![
                line("A-FURN", 0.0, 0.0, 1200.0, 0.0),
                line("A-FURN", 1200.0, 0.0, 1200.0, 600.0),
                line("A-FURN", 1200.0, 600.0, 0.0, 600.0),
                line("A-FURN", 0.0, 600.0, 0.0, 0.0),
            ],
            vec![],
            vec![],
        );
        let cands = detect_geometry_candidates(&doc);
        assert!(of_kind(&cands, GeoKind::Column).is_empty(), "{cands:?}");
        // 未知图层 400×400 矩形：判柱候选但默认不勾选
        let square = |layer: &str| CadPrimitive::Polyline {
            layer: layer.into(),
            pts: vec![(0.0, 0.0), (400.0, 0.0), (400.0, 400.0), (0.0, 400.0)],
            closed: true,
            color_idx: 7,
            block_instance: None,
        };
        let cands = detect_geometry_candidates(&make_doc(0.001, vec![square("0")], vec![], vec![]));
        let cols = of_kind(&cands, GeoKind::Column);
        assert_eq!(cols.len(), 1, "{cands:?}");
        assert!(
            cols[0].confidence < DEFAULT_CHECK_CONFIDENCE,
            "{}",
            cols[0].confidence
        );
        // 柱图层上的同尺寸矩形：正常高置信、默认勾选
        let cands =
            detect_geometry_candidates(&make_doc(0.001, vec![square("S-COLUMN")], vec![], vec![]));
        let cols = of_kind(&cands, GeoKind::Column);
        assert_eq!(cols.len(), 1, "{cands:?}");
        assert!(
            cols[0].confidence >= DEFAULT_CHECK_CONFIDENCE,
            "{}",
            cols[0].confidence
        );
    }

    #[test]
    fn shear_wall_layer_strip_is_concrete_wall_not_column() {
        // 剪力墙层闭合长条 1000×400（长宽比 2.5）：旧逻辑判柱，
        // 且跨类抑制把同位置墙候选删掉，只剩柱。应只出混凝土墙。
        let strip = |layer: &str, w: f64, h: f64| CadPrimitive::Polyline {
            layer: layer.into(),
            pts: vec![(0.0, 0.0), (w, 0.0), (w, h), (0.0, h)],
            closed: true,
            color_idx: 7,
            block_instance: None,
        };
        for (layer, w, h) in [
            ("剪力墙", 1000.0, 400.0),
            ("S-SHEAR-WALL", 800.0, 200.0),
            ("混凝土墙", 1200.0, 500.0),
        ] {
            let cands = detect_geometry_candidates(&make_doc(
                0.001,
                vec![strip(layer, w, h)],
                vec![],
                vec![],
            ));
            assert!(
                of_kind(&cands, GeoKind::Column).is_empty(),
                "{layer} {w}×{h} 不应判柱: {cands:?}"
            );
            let walls = of_kind(&cands, GeoKind::Wall);
            assert_eq!(walls.len(), 1, "{layer} {w}×{h}: {cands:?}");
            assert!(walls[0].is_concrete_wall, "{layer}: {:?}", walls[0]);
            assert!(
                (walls[0].length_m - w / 1000.0).abs() < 1e-6,
                "{:?}",
                walls[0]
            );
            assert!(
                (walls[0].width_m - h / 1000.0).abs() < 1e-6,
                "{:?}",
                walls[0]
            );
        }
        // 四条直线围成的剪力墙长条同理（非闭合多段线画法）
        let doc = make_doc(
            0.001,
            vec![
                line("剪力墙", 0.0, 0.0, 1000.0, 0.0),
                line("剪力墙", 1000.0, 0.0, 1000.0, 400.0),
                line("剪力墙", 1000.0, 400.0, 0.0, 400.0),
                line("剪力墙", 0.0, 400.0, 0.0, 0.0),
            ],
            vec![],
            vec![],
        );
        let cands = detect_geometry_candidates(&doc);
        assert!(of_kind(&cands, GeoKind::Column).is_empty(), "{cands:?}");
        let walls = of_kind(&cands, GeoKind::Wall);
        assert_eq!(walls.len(), 1, "{cands:?}");
        assert!(walls[0].is_concrete_wall, "{:?}", walls[0]);
    }

    #[test]
    fn column_layer_short_rectangle_is_column() {
        // 柱图层短矩形 600×500（四条直线）：判柱且默认勾选，
        // 柱边双线不另报墙
        let doc = make_doc(
            0.001,
            vec![
                line("S-COLUMN", 0.0, 0.0, 600.0, 0.0),
                line("S-COLUMN", 600.0, 0.0, 600.0, 500.0),
                line("S-COLUMN", 600.0, 500.0, 0.0, 500.0),
                line("S-COLUMN", 0.0, 500.0, 0.0, 0.0),
            ],
            vec![],
            vec![],
        );
        let cands = detect_geometry_candidates(&doc);
        let cols = of_kind(&cands, GeoKind::Column);
        assert_eq!(cols.len(), 1, "{cands:?}");
        assert!((cols[0].length_m - 0.6).abs() < 1e-6, "{:?}", cols[0]);
        assert!((cols[0].width_m - 0.5).abs() < 1e-6, "{:?}", cols[0]);
        assert!(
            cols[0].confidence >= DEFAULT_CHECK_CONFIDENCE,
            "{}",
            cols[0].confidence
        );
        assert!(of_kind(&cands, GeoKind::Wall).is_empty(), "{cands:?}");
    }

    #[test]
    fn brick_wall_layer_rectangle_not_column() {
        let rect = |w: f64, h: f64| CadPrimitive::Polyline {
            layer: "砖墙".into(),
            pts: vec![(0.0, 0.0), (w, 0.0), (w, h), (0.0, h)],
            closed: true,
            color_idx: 7,
            block_instance: None,
        };
        // 砖墙层方矩形 500×500：不判柱（旧逻辑判柱候选）
        let cands =
            detect_geometry_candidates(&make_doc(0.001, vec![rect(500.0, 500.0)], vec![], vec![]));
        assert!(of_kind(&cands, GeoKind::Column).is_empty(), "{cands:?}");
        // 砖墙层长条 600×370：出普通墙（非混凝土墙），不出柱
        let cands =
            detect_geometry_candidates(&make_doc(0.001, vec![rect(600.0, 370.0)], vec![], vec![]));
        assert!(of_kind(&cands, GeoKind::Column).is_empty(), "{cands:?}");
        let walls = of_kind(&cands, GeoKind::Wall);
        assert_eq!(walls.len(), 1, "{cands:?}");
        assert!(!walls[0].is_concrete_wall, "{:?}", walls[0]);
    }

    #[test]
    fn wall_column_overlap_resolved_by_layer_category() {
        // 同位置同尺寸的墙/柱候选重叠：按图层类别取舍，只留吻合者
        let cand = |kind: GeoKind, layer: &str| GeoCandidate {
            kind,
            confidence: 0.85,
            center: (500.0, 200.0),
            bounds: (0.0, 0.0, 1000.0, 400.0),
            length_m: 1.0,
            area_m2: 0.4,
            width_m: 0.4,
            label: String::new(),
            layer: layer.into(),
            is_concrete_wall: layer == "剪力墙",
            ..Default::default()
        };
        // 墙在剪力墙层、柱在未知层：留墙删柱
        let out = suppress_cross_kind(
            vec![cand(GeoKind::Wall, "剪力墙"), cand(GeoKind::Column, "0")],
            0.001,
        );
        assert_eq!(out.len(), 1, "{out:?}");
        assert_eq!(out[0].kind, GeoKind::Wall);
        // 墙在未知层、柱在柱层：留柱删墙（柱边线不报墙）
        let out = suppress_cross_kind(
            vec![cand(GeoKind::Wall, "0"), cand(GeoKind::Column, "S-COLUMN")],
            0.001,
        );
        assert_eq!(out.len(), 1, "{out:?}");
        assert_eq!(out[0].kind, GeoKind::Column);
    }

    #[test]
    fn tianzheng_xref_wall_layer_uncommon_thickness_default_checked() {
        // beta.18 回归（真图纸）：天正外部参照复合图层名 + 非常用
        // 墙厚 220mm 双线墙，须识别为墙且过默认勾选线，否则自动
        // 算量生成不出砌体 m³ 行；同几何放未知图层仍默认不勾选。
        let layer = "(2023)平面图05[新设-1]5[WALL]";
        assert_eq!(classify_layer_category(layer), ComponentCategory::Wall);
        for (name, checked) in [(layer, true), ("0", false)] {
            let doc = make_doc(
                0.001,
                vec![
                    line(name, 0.0, 0.0, 4200.0, 0.0),
                    line(name, 0.0, 220.0, 4200.0, 220.0),
                    // 碎段墙：对侧线被洞口打断，重叠仅 500mm
                    line(name, 0.0, 3000.0, 3000.0, 3000.0),
                    line(name, 1000.0, 3220.0, 1500.0, 3220.0),
                ],
                vec![],
                vec![],
            );
            let cands = detect_geometry_candidates(&doc);
            let walls = of_kind(&cands, GeoKind::Wall);
            assert!(!walls.is_empty(), "{name}: {cands:?}");
            let main = walls
                .iter()
                .max_by(|a, b| a.length_m.total_cmp(&b.length_m))
                .unwrap();
            assert!((main.width_m - 0.22).abs() < 0.01, "{main:?}");
            if checked {
                assert!(
                    main.confidence >= DEFAULT_CHECK_CONFIDENCE,
                    "墙图层非常用墙厚应默认勾选: {}",
                    main.confidence
                );
            } else {
                assert!(main.confidence < DEFAULT_CHECK_CONFIDENCE);
            }
        }
    }

    #[test]
    fn true_wall_still_high_confidence() {
        // 真墙：240mm 常用墙厚、长 3600mm 全重叠。墙图层高置信，
        // 未知图层（"0"）也过默认勾选线
        for (layer, min_conf) in [("A-WALL", 0.8), ("0", DEFAULT_CHECK_CONFIDENCE)] {
            let doc = make_doc(
                0.001,
                vec![
                    line(layer, 0.0, 0.0, 3600.0, 0.0),
                    line(layer, 0.0, 240.0, 3600.0, 240.0),
                ],
                vec![],
                vec![],
            );
            let cands = detect_geometry_candidates(&doc);
            let walls = of_kind(&cands, GeoKind::Wall);
            assert_eq!(walls.len(), 1, "{layer} {cands:?}");
            assert!(
                walls[0].confidence >= min_conf,
                "{layer} {}",
                walls[0].confidence
            );
        }
    }

    #[test]
    fn spec_code_parsing() {
        // 字母 + 2 位宽分米 + 2 位高分米
        assert_eq!(
            parse_door_window_spec("M0921"),
            Some(("M0921".to_string(), 900.0, 2100.0))
        );
        assert_eq!(
            parse_door_window_spec("C1515"),
            Some(("C1515".to_string(), 1500.0, 1500.0))
        );
        assert_eq!(
            parse_door_window_spec("M1021"),
            Some(("M1021".to_string(), 1000.0, 2100.0))
        );
        assert_eq!(
            parse_door_window_spec("C0915"),
            Some(("C0915".to_string(), 900.0, 1500.0))
        );
        assert_eq!(
            parse_door_window_spec("FM1021"),
            Some(("FM1021".to_string(), 1000.0, 2100.0))
        );
        // 编号嵌在块名中也可解析（后缀等级/前缀分隔）
        assert_eq!(
            parse_door_window_spec("M0921乙").map(|(c, _, _)| c),
            Some("M0921".to_string())
        );
        assert_eq!(
            parse_door_window_spec("A-C1815").map(|(c, w, h)| (c, w, h)),
            Some(("C1815".to_string(), 1800.0, 1500.0))
        );
        // 只取可解析者：FM乙 无尺寸不猜、KZ1 是柱编号、DOOR_900 非编号制
        assert_eq!(parse_door_window_spec("FM乙"), None);
        assert_eq!(parse_door_window_spec("KZ1"), None);
        assert_eq!(parse_door_window_spec("DOOR_900"), None);
        assert_eq!(parse_door_window_spec("M092"), None);
        // 分隔符归一、门连窗、非门窗缩写不认
        assert_eq!(
            parse_door_window_spec("FM-1021"),
            Some(("FM1021".to_string(), 1000.0, 2100.0))
        );
        assert_eq!(
            parse_door_window_spec("MC1521"),
            Some(("MC1521".to_string(), 1500.0, 2100.0))
        );
        assert_eq!(block_name_kind("MC1521"), Some(GeoKind::Door));
        assert_eq!(parse_door_window_spec("AM0921"), None);
        // 图块候选带规格：length_m 取规格宽 0.9（不是把 0921 读成 0.921）
        let blocks = vec![
            BlockInstance {
                layer: "门窗".into(),
                name: "M0921".into(),
                x: 0.0,
                y: 0.0,
                parent_instance: None,
                depth: 1,
            },
            BlockInstance {
                layer: "门窗".into(),
                name: "C1515".into(),
                x: 5000.0,
                y: 0.0,
                parent_instance: None,
                depth: 1,
            },
            BlockInstance {
                layer: "门窗".into(),
                name: "FM乙".into(),
                x: 10000.0,
                y: 0.0,
                parent_instance: None,
                depth: 1,
            },
        ];
        let cands = detect_geometry_candidates(&make_doc(0.001, vec![], vec![], blocks));
        let doors = of_kind(&cands, GeoKind::Door);
        assert_eq!(doors.len(), 2, "{cands:?}");
        let m = doors
            .iter()
            .find(|d| d.spec_code.as_deref() == Some("M0921"))
            .expect("M0921 门候选");
        assert_eq!(m.spec_width_mm, Some(900.0));
        assert_eq!(m.spec_height_mm, Some(2100.0));
        assert!((m.length_m - 0.9).abs() < 1e-9, "{}", m.length_m);
        // FM乙 判门但无规格
        assert!(doors.iter().any(|d| d.spec_code.is_none()), "{cands:?}");
        let wins = of_kind(&cands, GeoKind::Window);
        assert_eq!(wins.len(), 1, "{cands:?}");
        assert_eq!(wins[0].spec_code.as_deref(), Some("C1515"));
        assert_eq!(wins[0].spec_width_mm, Some(1500.0));
        assert_eq!(wins[0].spec_height_mm, Some(1500.0));
    }

    #[test]
    fn endpoints_filled_for_wall_door_window() {
        // 墙：中心线两端（原始坐标）
        let doc = make_doc(
            0.001,
            vec![
                line("0", 0.0, 0.0, 3600.0, 0.0),
                line("0", 0.0, 240.0, 3600.0, 240.0),
            ],
            vec![],
            vec![],
        );
        let cands = detect_geometry_candidates(&doc);
        let walls = of_kind(&cands, GeoKind::Wall);
        assert_eq!(walls[0].endpoints, Some(((0.0, 120.0), (3600.0, 120.0))));
        // 门：铰点到扇端
        let doc = make_doc(
            0.001,
            vec![
                CadPrimitive::Arc {
                    layer: "0".into(),
                    cx: 0.0,
                    cy: 0.0,
                    r: 900.0,
                    start_deg: 0.0,
                    end_deg: 90.0,
                    color_idx: 7,
                    block_instance: None,
                },
                line("0", 0.0, 0.0, 900.0, 0.0),
            ],
            vec![],
            vec![],
        );
        let cands = detect_geometry_candidates(&doc);
        let doors = of_kind(&cands, GeoKind::Door);
        assert_eq!(doors[0].endpoints, Some(((0.0, 0.0), (900.0, 0.0))));
        // 窗：平行线中心线两端
        let prims: Vec<_> = [0.0, 80.0, 160.0, 240.0]
            .iter()
            .map(|&y| line("0", 0.0, y, 1500.0, y))
            .collect();
        let cands = detect_geometry_candidates(&make_doc(0.001, prims, vec![], vec![]));
        let wins = of_kind(&cands, GeoKind::Window);
        assert_eq!(wins[0].endpoints, Some(((0.0, 120.0), (1500.0, 120.0))));
        // 旧 JSON 无新字段可反序列化（serde default）
        let old = r#"{"kind":"Wall","confidence":0.9,"center":[0,0],
            "bounds":[0,0,3600,240],"length_m":3.6,"area_m2":0.864,
            "width_m":0.24,"label":"墙","layer":"0"}"#;
        let cand: GeoCandidate = serde_json::from_str(old).expect("旧候选 JSON");
        assert_eq!(cand.endpoints, None);
        assert_eq!(cand.spec_code, None);
        assert_eq!(cand.material_class, WallMaterialClass::Unassigned);
        assert!(cand.material_basis.is_empty());
        assert_eq!(cand.exclusion_reason, None);
    }

    /// 双线墙图元对（mm）：水平墙长 len、厚 thick，左下角 (x,y)
    fn double_wall(layer: &str, x: f64, y: f64, len: f64, thick: f64) -> Vec<CadPrimitive> {
        vec![
            line(layer, x, y, x + len, y),
            line(layer, x, y + thick, x + len, y + thick),
        ]
    }

    #[test]
    fn wall_material_classification_beta5() {
        // 砖墙层/建筑 WALL 200 → 砌体；剪力墙层 → 剪力；
        // 混凝土墙层 → 混凝土墙；未知层 200 → 待指认
        for (layer, thick, want) in [
            ("砖墙", 240.0, WallMaterialClass::Masonry),
            ("WALL", 200.0, WallMaterialClass::Masonry),
            ("填充墙", 200.0, WallMaterialClass::Masonry),
            ("剪力墙", 250.0, WallMaterialClass::ShearWall),
            ("混凝土墙", 250.0, WallMaterialClass::ConcreteWall),
            ("0", 200.0, WallMaterialClass::Unassigned),
            // 建筑 WALL 300 无柱相连/S 轮廓证据 → 待指认不冒充砌体
            ("WALL", 300.0, WallMaterialClass::Unassigned),
        ] {
            let doc = make_doc(
                0.001,
                double_wall(layer, 0.0, 0.0, 4200.0, thick),
                vec![],
                vec![],
            );
            let cands = detect_geometry_candidates(&doc);
            let walls = of_kind(&cands, GeoKind::Wall);
            assert_eq!(walls.len(), 1, "{layer} {thick}: {cands:?}");
            assert_eq!(walls[0].material_class, want, "{layer}: {:?}", walls[0]);
            assert!(!walls[0].material_basis.is_empty(), "{layer}");
            assert_eq!(walls[0].is_concrete_wall, want.is_concrete(), "{layer}");
            assert!(
                walls[0].exclusion_reason.is_none(),
                "{layer}: {:?}",
                walls[0]
            );
        }
        // 建筑 WALL 300 与柱类图层柱相连 → 剪力墙
        let mut prims = double_wall("WALL", 0.0, 0.0, 4200.0, 300.0);
        prims.push(CadPrimitive::Polyline {
            layer: "S-COLUMN".into(),
            pts: vec![
                (4200.0, -100.0),
                (4700.0, -100.0),
                (4700.0, 400.0),
                (4200.0, 400.0),
            ],
            closed: true,
            color_idx: 7,
            block_instance: None,
        });
        let cands = detect_geometry_candidates(&make_doc(0.001, prims, vec![], vec![]));
        let walls = of_kind(&cands, GeoKind::Wall);
        assert_eq!(walls.len(), 1, "{cands:?}");
        assert_eq!(
            walls[0].material_class,
            WallMaterialClass::ShearWall,
            "{:?}",
            walls[0]
        );
        assert!(
            walls[0].material_basis.contains("与柱相连"),
            "{:?}",
            walls[0]
        );
    }

    #[test]
    fn stair_evtr_excluded_stairwell_wall_kept_beta5() {
        // STAIR/EVTR/看线双线 → 排除默认不勾；WALL 层楼梯间墙保留砌体
        let mut prims = Vec::new();
        prims.extend(double_wall("STAIR", 0.0, 0.0, 2400.0, 100.0));
        prims.extend(double_wall("EVTR", 0.0, 3000.0, 1500.0, 200.0));
        prims.extend(double_wall("A-看线", 0.0, 6000.0, 1500.0, 100.0));
        prims.extend(double_wall("WALL", 0.0, 9000.0, 3600.0, 200.0));
        let cands = detect_geometry_candidates(&make_doc(0.001, prims, vec![], vec![]));
        let walls = of_kind(&cands, GeoKind::Wall);
        assert_eq!(walls.len(), 4, "{cands:?}");
        for layer in ["STAIR", "EVTR", "A-看线"] {
            let w = walls.iter().find(|w| w.layer == layer).unwrap();
            assert!(w.exclusion_reason.is_some(), "{layer}: {w:?}");
            assert!(
                w.confidence < DEFAULT_CHECK_CONFIDENCE,
                "{layer} conf={}",
                w.confidence
            );
        }
        let kept = walls.iter().find(|w| w.layer == "WALL").unwrap();
        assert!(kept.exclusion_reason.is_none(), "{kept:?}");
        assert_eq!(kept.material_class, WallMaterialClass::Masonry);
        assert!(kept.confidence >= DEFAULT_CHECK_CONFIDENCE);
    }

    #[test]
    fn beta6_core_200_wall_unassigned_without_s_evidence() {
        // 通用 WALL 200 紧邻 EVTR 井道线、无 S 轮廓 → 待指认
        // （依据写缺 S 证据）；普通位置同墙 → 砌体；S 轮廓在
        // 附近但不重合（反证）→ 砌体；砌体名图层贴井道 → 砌体
        let mut prims = double_wall("WALL", 0.0, 0.0, 3600.0, 200.0);
        prims.push(line("EVTR", 0.0, 450.0, 3600.0, 450.0));
        prims.push(line("EVTR", 0.0, 650.0, 3600.0, 650.0));
        let cands = detect_geometry_candidates(&make_doc(0.001, prims, vec![], vec![]));
        let w = cands
            .iter()
            .find(|c| c.kind == GeoKind::Wall && c.layer == "WALL")
            .unwrap();
        assert_eq!(w.material_class, WallMaterialClass::Unassigned, "{w:?}");
        assert!(w.material_basis.contains("井道"), "{}", w.material_basis);
        assert!(
            w.material_basis.contains("无S-结构参照轮廓"),
            "{}",
            w.material_basis
        );
        assert!(w.exclusion_reason.is_none(), "{w:?}");
        // 普通隔墙位置：无井道线 → 砌体
        let cands = detect_geometry_candidates(&make_doc(
            0.001,
            double_wall("WALL", 0.0, 0.0, 3600.0, 200.0),
            vec![],
            vec![],
        ));
        let w = of_kind(&cands, GeoKind::Wall)[0];
        assert_eq!(w.material_class, WallMaterialClass::Masonry, "{w:?}");
        // S 轮廓在 6m 内但不重合 → 反证，保持砌体
        let mut prims = double_wall("WALL", 0.0, 0.0, 3600.0, 200.0);
        prims.push(line("EVTR", 0.0, 450.0, 3600.0, 450.0));
        prims.push(CadPrimitive::Polyline {
            layer: "S-1#楼$0$WALL".into(),
            pts: vec![
                (0.0, 3000.0),
                (3600.0, 3000.0),
                (3600.0, 3200.0),
                (0.0, 3200.0),
            ],
            closed: true,
            color_idx: 7,
            block_instance: None,
        });
        let cands = detect_geometry_candidates(&make_doc(0.001, prims, vec![], vec![]));
        let w = cands
            .iter()
            .find(|c| c.kind == GeoKind::Wall && c.layer == "WALL")
            .unwrap();
        assert_eq!(w.material_class, WallMaterialClass::Masonry, "{w:?}");
        // 明确砌体图层名贴井道仍砌体（材料证据优先）
        let mut prims = double_wall("填充墙", 0.0, 0.0, 3600.0, 200.0);
        prims.push(line("EVTR", 0.0, 450.0, 3600.0, 450.0));
        let cands = detect_geometry_candidates(&make_doc(0.001, prims, vec![], vec![]));
        let w = cands
            .iter()
            .find(|c| c.kind == GeoKind::Wall && c.layer == "填充墙")
            .unwrap();
        assert_eq!(w.material_class, WallMaterialClass::Masonry, "{w:?}");
    }

    #[test]
    fn s_reference_overlap_marks_arch_wall_shear_beta5() {
        // 建筑 WALL 200 与 S-结构墙轮廓重合 → 剪力墙；
        // S-候选本身剪力但带排除原因默认不勾防双计，两者都保留
        let mut prims = double_wall("WALL", 0.0, 0.0, 6000.0, 200.0);
        prims.push(CadPrimitive::Polyline {
            layer: "S-1#楼-2023$0$WALL".into(),
            pts: vec![(0.0, 0.0), (6000.0, 0.0), (6000.0, 200.0), (0.0, 200.0)],
            closed: true,
            color_idx: 7,
            block_instance: None,
        });
        let cands = detect_geometry_candidates(&make_doc(0.001, prims, vec![], vec![]));
        let walls = of_kind(&cands, GeoKind::Wall);
        let arch = walls
            .iter()
            .find(|w| w.layer == "WALL")
            .unwrap_or_else(|| panic!("建筑墙被抑制: {cands:?}"));
        assert_eq!(
            arch.material_class,
            WallMaterialClass::ShearWall,
            "{arch:?}"
        );
        assert!(arch.material_basis.contains("重合"), "{arch:?}");
        assert!(arch.exclusion_reason.is_none());
        assert!(arch.confidence >= DEFAULT_CHECK_CONFIDENCE);
        let sref = walls
            .iter()
            .find(|w| is_structural_reference_layer(&w.layer))
            .unwrap_or_else(|| panic!("S-候选缺失: {cands:?}"));
        assert_eq!(
            sref.material_class,
            WallMaterialClass::ShearWall,
            "{sref:?}"
        );
        assert!(sref.exclusion_reason.is_some(), "{sref:?}");
        assert!(sref.confidence < DEFAULT_CHECK_CONFIDENCE, "{sref:?}");
        // 点取建筑墙面线应拾建筑墙而非 S-参照/柱窗
        let idx = cands.iter().position(|c| c.layer == "WALL").unwrap();
        assert_eq!(
            nearest_geo_candidate(&cands, 3000.0, 0.0, 300.0),
            Some(idx),
            "{cands:?}"
        );
    }

    #[test]
    fn isolated_cluster_excluded_beta5() {
        // 主体：10 道长墙（连通阈值内成团，总长>50m）；
        // 20m 外标高表式小双线（0 层）→ 孤立簇排除
        let mut prims = Vec::new();
        for i in 0..10 {
            prims.extend(double_wall("WALL", 0.0, i as f64 * 2000.0, 8000.0, 200.0));
        }
        prims.extend(double_wall("0", 30000.0, 0.0, 1000.0, 300.0));
        let cands = detect_geometry_candidates(&make_doc(0.001, prims, vec![], vec![]));
        let walls = of_kind(&cands, GeoKind::Wall);
        let table: Vec<_> = walls.iter().filter(|w| w.layer == "0").collect();
        assert_eq!(table.len(), 1, "{cands:?}");
        assert!(
            table[0]
                .exclusion_reason
                .as_deref()
                .is_some_and(|r| r.contains("孤立簇")),
            "{:?}",
            table[0]
        );
        assert!(table[0].confidence < DEFAULT_CHECK_CONFIDENCE);
        assert!(
            walls
                .iter()
                .filter(|w| w.layer == "WALL")
                .all(|w| w.exclusion_reason.is_none()),
            "{walls:?}"
        );
    }

    #[test]
    fn pick_brick_wall_face_over_column_bounds_beta5() {
        // 真图坐标量级下点砖墙面线：柱 bounds 覆盖同点（距0）
        // 不得抢拾；墙按墙体计距为 0 且同距墙优先
        let (ox, oy) = (9_000_000.0, -2_900_000.0);
        let mut wall = cand(
            GeoKind::Wall,
            0.9,
            (ox + 3000.0, oy + 100.0),
            (ox, oy, ox + 6000.0, oy + 200.0),
        );
        wall.layer = "WALL".into();
        wall.material_class = WallMaterialClass::Masonry;
        wall.endpoints = Some(((ox, oy + 100.0), (ox + 6000.0, oy + 100.0)));
        let col = cand(
            GeoKind::Column,
            0.98,
            (ox + 3000.0, oy + 100.0),
            (ox + 2750.0, oy - 150.0, ox + 3250.0, oy + 350.0),
        );
        let cands = vec![col, wall];
        // 墙面线点 (ox+3000, oy) 与中心线点都拾墙
        assert_eq!(
            nearest_geo_candidate(&cands, ox + 3000.0, oy, 300.0),
            Some(1)
        );
        assert_eq!(
            nearest_geo_candidate(&cands, ox + 3000.0, oy + 100.0, 300.0),
            Some(1)
        );
        // 远离墙的柱内点仍拾柱
        assert_eq!(
            nearest_geo_candidate(&cands, ox + 3000.0, oy + 340.0, 300.0),
            Some(0)
        );
    }

    #[test]
    fn demo_drawing_smoke() {
        // 内置示例：2 根圆柱（COLUMN 层圆）+ 2 个门图块；单线墙不报几何墙
        let doc = crate::build_demo_drawing();
        let cands = detect_geometry_candidates(&doc);
        assert_eq!(of_kind(&cands, GeoKind::Column).len(), 2, "{cands:?}");
        assert_eq!(of_kind(&cands, GeoKind::Door).len(), 2, "{cands:?}");
        assert!(of_kind(&cands, GeoKind::Wall).is_empty(), "{cands:?}");
        assert!(of_kind(&cands, GeoKind::Window).is_empty(), "{cands:?}");
    }
}

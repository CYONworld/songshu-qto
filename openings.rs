//! 扣洞口规则（beta.5）：墙体量测生成公式时扣除门窗洞口面积，
//! 洞口以门窗量测变量（如 `D01_M010`）引用，保持逐项可追溯；
//! 附带洞口矩形重叠、墙段交叉/共线重叠的几何检测提示数据。

use crate::{CalcRow, MeasureKind, MeasurementRecord, Specialty};
use serde::{Deserialize, Serialize};

/// 扣洞口生成选项。高度/厚度用「表达式」而非数值，可直接引用工程参数
/// （默认 `层高` / `墙厚`），也可填字面量（如 "3.0"）或留空厚度生成面积公式。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WallDeductionOptions {
    /// 墙高表达式，墙长量测时用；默认引用工程参数「层高」
    pub height_expr: String,
    /// 墙厚表达式；默认引用工程参数「墙厚」（墙按体积 m³ 结算）。
    /// 留空 = 只算净墙面面积（m²，抹灰/涂料用，非墙体结算）
    pub thickness_expr: String,
    /// 小于等于此面积（m²）的洞口不扣除（如清单规则 0.3m² 以内孔洞不扣）；
    /// 默认 0 = 全部扣除。被跳过的洞口记入结果 `skipped_opening_ids` 并提示。
    pub min_deduct_area_m2: f64,
}

impl Default for WallDeductionOptions {
    fn default() -> Self {
        Self {
            height_expr: "层高".into(),
            thickness_expr: "墙厚".into(),
            min_deduct_area_m2: 0.0,
        }
    }
}

/// 扣洞口提示类别（数据层，界面据此着色/定位）。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum OpeningIssueKind {
    /// 洞口总面积 >= 毛墙面面积，净量为负或零，疑似洞口重复/墙长错误
    OpeningsExceedWall,
    /// 同一洞口量测被重复传入（已去重，只扣一次）
    DuplicateOpening,
    /// 洞口量测不是面积类，已忽略
    NonAreaOpening,
    /// 洞口面积 <= 扣减门槛，按规则不扣
    BelowDeductThreshold,
    /// 两个洞口矩形互相重叠，重复扣减风险
    OpeningOverlap,
    /// 两段墙线交叉（非端点相接）
    WallCrossing,
    /// 两段墙线共线重叠，墙长重复计算风险
    WallCollinearOverlap,
}

impl OpeningIssueKind {
    pub fn label(&self) -> &'static str {
        match self {
            Self::OpeningsExceedWall => "洞口超墙面",
            Self::DuplicateOpening => "洞口重复",
            Self::NonAreaOpening => "洞口非面积量测",
            Self::BelowDeductThreshold => "洞口未达扣减门槛",
            Self::OpeningOverlap => "洞口重叠",
            Self::WallCrossing => "墙线交叉",
            Self::WallCollinearOverlap => "墙线共线重叠",
        }
    }
}

/// 一条扣洞口/几何提示。`measurement_ids` 为涉及的量测 id（可反向定位图纸）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OpeningIssue {
    pub kind: OpeningIssueKind,
    pub message: String,
    pub measurement_ids: Vec<String>,
    /// 重叠面积（m²），洞口重叠时有值
    #[serde(default)]
    pub overlap_area_m2: Option<f64>,
    /// 共线重叠长度（m），墙线共线重叠时有值
    #[serde(default)]
    pub overlap_length_m: Option<f64>,
    /// 交叉点坐标（米，图纸坐标换算后），墙线交叉时有值
    #[serde(default)]
    pub intersection: Option<(f64, f64)>,
}

impl OpeningIssue {
    fn new(kind: OpeningIssueKind, message: String, ids: Vec<String>) -> Self {
        Self {
            kind,
            message,
            measurement_ids: ids,
            overlap_area_m2: None,
            overlap_length_m: None,
            intersection: None,
        }
    }
}

/// 墙体扣洞口公式生成结果。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WallFormulaResult {
    /// 生成公式，如 `(D01_M001[墙长]*层高[层高]-D01_M010[扣洞口:…])*墙厚[墙厚]`
    pub formula: String,
    /// 结果单位："m³"（含厚度）或 "m²"（厚度留空）
    pub unit: String,
    /// 毛墙面面积（m²）；墙长量测时需高度数值才能算，无则为 None
    pub gross_area_m2: Option<f64>,
    /// 实际扣除的洞口总面积（m²）
    pub deducted_area_m2: f64,
    /// 净墙面面积（m²）= 毛 - 扣；毛面积未知时为 None
    pub net_area_m2: Option<f64>,
    /// 实际扣除的洞口量测 id（公式中逐项引用）
    pub deducted_opening_ids: Vec<String>,
    /// 未扣除的洞口量测 id（重复/非面积/未达门槛）
    pub skipped_opening_ids: Vec<String>,
    pub issues: Vec<OpeningIssue>,
}

/// 由墙体量测 + 门窗洞口量测生成扣洞口公式。
///
/// - 墙量测为长度类：毛面积 = `墙id[墙长]*height_expr[层高]`；
/// - 墙量测为面积类：毛面积 = `墙id[墙面毛面积]`（忽略 height_expr）；
/// - 洞口量测须为面积类，逐项 `-洞口id[扣洞口:标签]`；
/// - `height_value_m` 仅用于毛/净面积数值预览与超扣检测（公式仍引用表达式），
///   墙长量测且不传时 `gross_area_m2/net_area_m2` 为 None。
pub fn build_wall_deduction_formula(
    wall: &MeasurementRecord,
    openings: &[MeasurementRecord],
    opts: &WallDeductionOptions,
    height_value_m: Option<f64>,
) -> Result<WallFormulaResult, String> {
    if wall.id.trim().is_empty() {
        return Err("墙体量测 id 不能为空".into());
    }
    let height_expr = opts.height_expr.trim();
    let (gross_expr, gross_area) = match wall.kind {
        MeasureKind::Length => {
            if height_expr.is_empty() {
                return Err("墙长量测生成扣洞口公式需要墙高表达式（如工程参数「层高」）".into());
            }
            (
                format!(
                    "{}[墙长:{}]*{}[层高]",
                    wall.id,
                    short_label(&wall.label),
                    height_expr
                ),
                height_value_m.map(|h| wall.raw_value * h),
            )
        }
        MeasureKind::Area => (
            format!("{}[墙面毛面积:{}]", wall.id, short_label(&wall.label)),
            Some(wall.raw_value),
        ),
        MeasureKind::Count => return Err("墙体量测不能是数量类，无法生成扣洞口公式".into()),
    };

    let mut issues = Vec::new();
    let mut deducted_ids: Vec<String> = Vec::new();
    let mut skipped_ids: Vec<String> = Vec::new();
    let mut deduct_terms: Vec<String> = Vec::new();
    let mut deducted_area = 0.0;
    for op in openings {
        if deducted_ids.contains(&op.id) || skipped_ids.contains(&op.id) {
            issues.push(OpeningIssue::new(
                OpeningIssueKind::DuplicateOpening,
                format!("洞口量测 {}（{}）重复传入，已只扣一次", op.id, op.label),
                vec![op.id.clone()],
            ));
            continue;
        }
        if op.kind != MeasureKind::Area {
            skipped_ids.push(op.id.clone());
            issues.push(OpeningIssue::new(
                OpeningIssueKind::NonAreaOpening,
                format!(
                    "洞口量测 {}（{}）是{}类而非面积，未扣除",
                    op.id,
                    op.label,
                    op.kind.label()
                ),
                vec![op.id.clone()],
            ));
            continue;
        }
        if op.raw_value <= opts.min_deduct_area_m2 {
            skipped_ids.push(op.id.clone());
            issues.push(OpeningIssue::new(
                OpeningIssueKind::BelowDeductThreshold,
                format!(
                    "洞口 {}（{}）面积 {:.3}m² 未超过扣减门槛 {:.3}m²，按规则不扣",
                    op.id, op.label, op.raw_value, opts.min_deduct_area_m2
                ),
                vec![op.id.clone()],
            ));
            continue;
        }
        deducted_ids.push(op.id.clone());
        deducted_area += op.raw_value;
        deduct_terms.push(format!("{}[扣洞口:{}]", op.id, short_label(&op.label)));
    }

    let net_area = gross_area.map(|g| g - deducted_area);
    if let (Some(g), Some(net)) = (gross_area, net_area) {
        if net <= 0.0 && deducted_area > 0.0 {
            issues.push(OpeningIssue::new(
                OpeningIssueKind::OpeningsExceedWall,
                format!(
                    "洞口总面积 {deducted_area:.3}m² 已达到/超过毛墙面 {g:.3}m²，净量 {net:.3}m²，请核对墙长、层高与洞口是否重复"
                ),
                deducted_ids.clone(),
            ));
        }
    }

    let net_expr = if deduct_terms.is_empty() {
        gross_expr
    } else {
        format!("({gross_expr}-{})", deduct_terms.join("-"))
    };
    let thickness_expr = opts.thickness_expr.trim();
    // 抹灰面积/墙体积公式统一下限 0：洞口超毛墙面时不产生负工程量
    // （超额仍由上方 OpeningsExceedWall 提示人工核对）
    let (formula, unit) = if thickness_expr.is_empty() {
        (format!("MAX(0,{net_expr})"), "m²".to_string())
    } else {
        (
            format!("MAX(0,{net_expr}*{thickness_expr}[墙厚])"),
            "m³".to_string(),
        )
    };

    Ok(WallFormulaResult {
        formula,
        unit,
        gross_area_m2: gross_area,
        deducted_area_m2: deducted_area,
        net_area_m2: net_area,
        deducted_opening_ids: deducted_ids,
        skipped_opening_ids: skipped_ids,
        issues,
    })
}

/// 生成扣洞口墙体计算行（来源追溯到墙量测，状态待核对），同时返回公式详情/提示。
pub fn build_wall_row(
    level: u8,
    name: impl Into<String>,
    wall: &MeasurementRecord,
    openings: &[MeasurementRecord],
    opts: &WallDeductionOptions,
    height_value_m: Option<f64>,
) -> Result<(CalcRow, WallFormulaResult), String> {
    let result = build_wall_deduction_formula(wall, openings, opts, height_value_m)?;
    let mut note = if result.deducted_opening_ids.is_empty() {
        "墙体量测生成，无洞口扣除".to_string()
    } else {
        format!(
            "扣门窗洞口 {} 处（{}）",
            result.deducted_opening_ids.len(),
            result.deducted_opening_ids.join("、")
        )
    };
    // 结算口径区分：含墙厚 = 墙体积 m³；厚度留空 = 净墙面面积 m²
    // （抹灰/涂料用），名称/特征明示，避免墙按面积结算的误读
    let name = name.into();
    let (name, feature) = if result.unit == "m³" {
        note.push_str("；墙按体积 m³ 结算，洞口面积只作扣减，门窗按规格以樘计量");
        (name, "墙按体积 m³ 结算，扣门窗洞口面积".to_string())
    } else {
        note.push_str("；净墙面面积 m² 供抹灰/涂料，非墙体体积结算（墙按 m³）");
        let distinguished = ["墙面", "抹灰", "涂料", "面积"]
            .iter()
            .any(|k| name.contains(k));
        let name = if distinguished {
            name
        } else {
            format!("{name}墙面面积")
        };
        (name, "墙面抹灰/涂料按面积 m² 结算，扣门窗洞口".to_string())
    };
    let mut row = CalcRow::item_from_measurement(
        level,
        Specialty::Civil,
        name,
        result.formula.clone(),
        result.unit.clone(),
        note,
        wall,
    );
    row.item_feature = feature;
    Ok((row, result))
}

/// 一个洞口及其挂载信息（beta.27）：挂载到哪面墙（墙厚）决定
/// 洞口面积扣到哪个墙厚组；未挂载（如外窗未落到任何墙段）
/// 不得扣墙体积/抹灰，只能按樘计数并提示复核。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MountedOpening {
    pub measurement: MeasurementRecord,
    /// 挂载墙厚（m）；None = 未指明（旧口径，调用方推定归组）
    #[serde(default)]
    pub wall_thickness_m: Option<f64>,
    /// 明确未挂载到任何墙段：不扣墙体积/抹灰（优先于墙厚字段）
    #[serde(default)]
    pub unmounted: bool,
}

impl MountedOpening {
    pub fn mounted(measurement: MeasurementRecord, wall_thickness_m: f64) -> Self {
        Self {
            measurement,
            wall_thickness_m: Some(wall_thickness_m),
            unmounted: false,
        }
    }
    pub fn unmounted(measurement: MeasurementRecord) -> Self {
        Self {
            measurement,
            wall_thickness_m: None,
            unmounted: true,
        }
    }
}

/// 洞口按挂载墙厚归组结果。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OpeningGrouping {
    /// 按挂载墙厚 mm 分组的洞口量测（扣到对应墙厚组）
    pub by_thickness_mm: std::collections::BTreeMap<i64, Vec<MeasurementRecord>>,
    /// 未指明挂载墙厚的洞口（旧口径，调用方推定归组并提示）
    pub unspecified: Vec<MeasurementRecord>,
    /// 明确未挂载的洞口：不扣墙体积/抹灰
    pub unmounted: Vec<MeasurementRecord>,
}

impl OpeningGrouping {
    /// 某墙厚组洞口面积合计（m²，仅面积类量测）。
    pub fn area_for_thickness_mm(&self, thickness_mm: i64) -> f64 {
        self.by_thickness_mm
            .get(&thickness_mm)
            .map(|v| {
                v.iter()
                    .filter(|m| m.kind == MeasureKind::Area)
                    .map(|m| m.raw_value)
                    .sum()
            })
            .unwrap_or(0.0)
    }
    /// 未挂载洞口面积合计（m²，未扣除量，提示复核用）。
    pub fn unmounted_area_m2(&self) -> f64 {
        self.unmounted
            .iter()
            .filter(|m| m.kind == MeasureKind::Area)
            .map(|m| m.raw_value)
            .sum()
    }
}

/// 洞口按挂载墙厚归组：未挂载单列（不进任何墙厚组），
/// 未指明单列（不擅自塞进默认墙厚组，由调用方决定推定口径）。
pub fn group_openings_by_mounted_thickness(openings: &[MountedOpening]) -> OpeningGrouping {
    let mut grouping = OpeningGrouping::default();
    for op in openings {
        if op.unmounted {
            grouping.unmounted.push(op.measurement.clone());
        } else if let Some(t) = op.wall_thickness_m.filter(|t| t.is_finite() && *t > 0.0) {
            let mm = (t * 1000.0).round() as i64;
            grouping
                .by_thickness_mm
                .entry(mm)
                .or_default()
                .push(op.measurement.clone());
        } else {
            grouping.unspecified.push(op.measurement.clone());
        }
    }
    grouping
}

fn short_label(label: &str) -> String {
    // 注释里不能含 []，去掉并截断，避免破坏公式注释语法
    let cleaned: String = label
        .chars()
        .filter(|c| !matches!(c, '[' | ']' | '【' | '】'))
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.chars().count() > 24 {
        format!("{}…", trimmed.chars().take(24).collect::<String>())
    } else if trimmed.is_empty() {
        "量测".to_string()
    } else {
        trimmed.to_string()
    }
}

// ---------- 几何检测：洞口重叠 / 墙线交叉·共线重叠 ----------

/// 洞口矩形（米制坐标，图纸坐标换算后），重叠检测用。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OpeningRect {
    pub measurement_id: String,
    pub label: String,
    pub min_x: f64,
    pub min_y: f64,
    pub max_x: f64,
    pub max_y: f64,
}

impl OpeningRect {
    pub fn new(
        measurement_id: impl Into<String>,
        label: impl Into<String>,
        x: f64,
        y: f64,
        width_m: f64,
        height_m: f64,
    ) -> Self {
        Self {
            measurement_id: measurement_id.into(),
            label: label.into(),
            min_x: x.min(x + width_m),
            min_y: y.min(y + height_m),
            max_x: x.max(x + width_m),
            max_y: y.max(y + height_m),
        }
    }
    pub fn area_m2(&self) -> f64 {
        (self.max_x - self.min_x).max(0.0) * (self.max_y - self.min_y).max(0.0)
    }
}

/// 检测洞口矩形两两重叠（重叠面积 > `tol_area_m2` 才报，默认建议 1e-6）。
/// 重叠意味着同一洞口面积会被重复扣除，须人工确认。
pub fn detect_opening_overlaps(rects: &[OpeningRect], tol_area_m2: f64) -> Vec<OpeningIssue> {
    let mut out = Vec::new();
    for i in 0..rects.len() {
        for j in (i + 1)..rects.len() {
            let (a, b) = (&rects[i], &rects[j]);
            let ox = a.max_x.min(b.max_x) - a.min_x.max(b.min_x);
            let oy = a.max_y.min(b.max_y) - a.min_y.max(b.min_y);
            if ox > 0.0 && oy > 0.0 {
                let area = ox * oy;
                if area > tol_area_m2 {
                    let mut issue = OpeningIssue::new(
                        OpeningIssueKind::OpeningOverlap,
                        format!(
                            "洞口 {}（{}）与 {}（{}）重叠 {area:.3}m²，扣洞口时可能重复扣除，请确认",
                            a.measurement_id, a.label, b.measurement_id, b.label
                        ),
                        vec![a.measurement_id.clone(), b.measurement_id.clone()],
                    );
                    issue.overlap_area_m2 = Some(area);
                    out.push(issue);
                }
            }
        }
    }
    out
}

/// 墙段（米制坐标），交叉/共线重叠检测用。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WallSegment {
    pub measurement_id: String,
    pub label: String,
    pub start: (f64, f64),
    pub end: (f64, f64),
}

/// 检测墙段两两关系：真交叉（交点不在任一端点）与共线重叠（重叠长度 > tol）。
/// 端点相接（T 形/转角）是正常墙体连接，不报。
pub fn detect_wall_crossings(segments: &[WallSegment], tol_m: f64) -> Vec<OpeningIssue> {
    let mut out = Vec::new();
    for i in 0..segments.len() {
        for j in (i + 1)..segments.len() {
            let (a, b) = (&segments[i], &segments[j]);
            if let Some(issue) = segment_relation(a, b, tol_m) {
                out.push(issue);
            }
        }
    }
    out
}

fn segment_relation(a: &WallSegment, b: &WallSegment, tol: f64) -> Option<OpeningIssue> {
    let (p, p2) = (a.start, a.end);
    let (q, q2) = (b.start, b.end);
    let r = (p2.0 - p.0, p2.1 - p.1);
    let s = (q2.0 - q.0, q2.1 - q.1);
    let r_len = (r.0 * r.0 + r.1 * r.1).sqrt();
    let s_len = (s.0 * s.0 + s.1 * s.1).sqrt();
    if r_len < tol || s_len < tol {
        return None;
    }
    let cross = |u: (f64, f64), v: (f64, f64)| u.0 * v.1 - u.1 * v.0;
    let denom = cross(r, s);
    let qp = (q.0 - p.0, q.1 - p.1);
    // 平行判定：|sinθ| 足够小
    if denom.abs() <= 1e-9 * r_len * s_len {
        // 共线判定：q 到 a 所在直线的距离
        let dist = cross(qp, r).abs() / r_len;
        if dist > tol {
            return None; // 平行不共线
        }
        // 投影到 a 的参数轴 [0, r_len] 求重叠
        let unit = (r.0 / r_len, r.1 / r_len);
        let proj = |pt: (f64, f64)| (pt.0 - p.0) * unit.0 + (pt.1 - p.1) * unit.1;
        let (b0, b1) = (proj(q), proj(q2));
        let (lo, hi) = (b0.min(b1), b0.max(b1));
        let overlap = hi.min(r_len) - lo.max(0.0);
        if overlap > tol {
            let mut issue = OpeningIssue::new(
                OpeningIssueKind::WallCollinearOverlap,
                format!(
                    "墙段 {}（{}）与 {}（{}）共线重叠 {overlap:.3}m，墙长可能重复计算，请确认",
                    a.measurement_id, a.label, b.measurement_id, b.label
                ),
                vec![a.measurement_id.clone(), b.measurement_id.clone()],
            );
            issue.overlap_length_m = Some(overlap);
            return Some(issue);
        }
        return None;
    }
    let t = cross(qp, s) / denom;
    let u = cross(qp, r) / denom;
    if (0.0..=1.0).contains(&t) && (0.0..=1.0).contains(&u) {
        let point = (p.0 + t * r.0, p.1 + t * r.1);
        // 交点落在任一端点附近 = 正常相接（转角/T 接），不报
        let near_endpoint = [p, p2, q, q2]
            .iter()
            .any(|e| ((point.0 - e.0).powi(2) + (point.1 - e.1).powi(2)).sqrt() <= tol);
        if near_endpoint {
            return None;
        }
        let mut issue = OpeningIssue::new(
            OpeningIssueKind::WallCrossing,
            format!(
                "墙段 {}（{}）与 {}（{}）交叉于 ({:.3}, {:.3})，请确认是十字墙交点还是重复描线",
                a.measurement_id, a.label, b.measurement_id, b.label, point.0, point.1
            ),
            vec![a.measurement_id.clone(), b.measurement_id.clone()],
        );
        issue.intersection = Some(point);
        return Some(issue);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ProjectDoc;
    use crate::evaluate_tree;
    use crate::params::default_parameters;

    fn meas(id: &str, kind: MeasureKind, value: f64, unit: &str, label: &str) -> MeasurementRecord {
        MeasurementRecord {
            id: id.into(),
            drawing_id: "D01".into(),
            layer: "WALL".into(),
            kind,
            raw_value: value,
            unit: unit.into(),
            label: label.into(),
        }
    }

    #[test]
    fn wall_length_deducts_opening_vars_and_evaluates() {
        let wall = meas(
            "D01_M001",
            MeasureKind::Length,
            42.0,
            "m",
            "D01 / WALL / 墙长",
        );
        let door = meas("D01_M010", MeasureKind::Area, 1.89, "m²", "门 M0921 洞口");
        let win = meas("D01_M011", MeasureKind::Area, 9.0, "m²", "窗 C1515 洞口x4");
        let opts = WallDeductionOptions::default();
        let (row, res) = build_wall_row(
            2,
            "一层砌体墙",
            &wall,
            &[door.clone(), win.clone()],
            &opts,
            Some(3.0),
        )
        .unwrap();
        assert_eq!(res.unit, "m³");
        assert!(res.formula.contains("D01_M001[墙长:"), "{}", res.formula);
        assert!(res.formula.contains("*层高[层高]"), "{}", res.formula);
        assert!(res.formula.contains("-D01_M010[扣洞口:"), "{}", res.formula);
        assert!(res.formula.contains("-D01_M011[扣洞口:"), "{}", res.formula);
        assert!(res.formula.starts_with("MAX(0,"), "{}", res.formula);
        assert!(res.formula.ends_with("*墙厚[墙厚])"), "{}", res.formula);
        assert_eq!(res.gross_area_m2, Some(126.0));
        assert!((res.deducted_area_m2 - 10.89).abs() < 1e-9);
        assert!((res.net_area_m2.unwrap() - 115.11).abs() < 1e-9);
        assert!(res.issues.is_empty());
        assert_eq!(row.source_measurement_id.as_deref(), Some("D01_M001"));

        // 公式可求值：(42*3-1.89-9)*0.24 = 27.6264
        let doc = ProjectDoc {
            rows: vec![row],
            measurements: vec![wall, door, win],
            parameters: default_parameters(),
            ..Default::default()
        };
        let evals = evaluate_tree(&doc);
        assert!(
            (evals[0].subtotal.clone().unwrap() - 27.626).abs() < 1e-9,
            "{:?}",
            evals[0].subtotal
        );
    }

    #[test]
    fn wall_area_and_threshold_duplicate_nonarea() {
        let wall = meas("D01_M002", MeasureKind::Area, 30.0, "m²", "墙面");
        let small = meas("D01_M020", MeasureKind::Area, 0.2, "m²", "小孔洞");
        let cnt = meas("D01_M021", MeasureKind::Count, 2.0, "樘", "门樘数");
        let big = meas("D01_M022", MeasureKind::Area, 2.1, "m²", "门洞");
        let opts = WallDeductionOptions {
            thickness_expr: String::new(),
            min_deduct_area_m2: 0.3,
            ..Default::default()
        };
        let res = build_wall_deduction_formula(&wall, &[small, cnt, big.clone(), big], &opts, None)
            .unwrap();
        assert_eq!(res.unit, "m²"); // 厚度留空 -> 面积
        assert_eq!(res.deducted_opening_ids, vec!["D01_M022"]);
        assert_eq!(res.skipped_opening_ids.len(), 2);
        let kinds: Vec<_> = res.issues.iter().map(|i| i.kind).collect();
        assert!(kinds.contains(&OpeningIssueKind::BelowDeductThreshold));
        assert!(kinds.contains(&OpeningIssueKind::NonAreaOpening));
        assert!(kinds.contains(&OpeningIssueKind::DuplicateOpening));
        assert!((res.net_area_m2.unwrap() - 27.9).abs() < 1e-9);
        // 厚度留空的行是墙面面积（m²），名称/特征与墙体积行区分
        let (area_row, _) = build_wall_row(1, "一层砌体墙", &wall, &[], &opts, None).unwrap();
        assert_eq!(area_row.unit, "m²");
        assert_eq!(area_row.name, "一层砌体墙墙面面积");
        assert!(area_row.item_feature.contains("墙面抹灰"));
        assert!(area_row.note.contains("非墙体体积"));
        // 含墙厚默认行：墙体积 m³
        let (vol_row, _) = build_wall_row(
            1,
            "一层砌体墙",
            &wall,
            &[],
            &WallDeductionOptions::default(),
            None,
        )
        .unwrap();
        assert_eq!(vol_row.unit, "m³");
        assert_eq!(vol_row.name, "一层砌体墙");
        assert!(vol_row.item_feature.contains("m³"));
    }

    #[test]
    fn openings_exceed_wall_warns() {
        let wall = meas("D01_M003", MeasureKind::Length, 5.0, "m", "短墙");
        let win = meas("D01_M030", MeasureKind::Area, 20.0, "m²", "大窗");
        let res = build_wall_deduction_formula(
            &wall,
            &[win],
            &WallDeductionOptions::default(),
            Some(3.0),
        )
        .unwrap();
        assert_eq!(res.net_area_m2, Some(-5.0));
        // 公式下限 0：净量预览为负仅作提示，工程量不为负
        assert!(res.formula.starts_with("MAX(0,"), "{}", res.formula);
        assert!(
            res.issues
                .iter()
                .any(|i| i.kind == OpeningIssueKind::OpeningsExceedWall)
        );
        // 数量类墙量测直接报错
        let bad = meas("D01_M004", MeasureKind::Count, 3.0, "个", "x");
        assert!(
            build_wall_deduction_formula(&bad, &[], &WallDeductionOptions::default(), None)
                .is_err()
        );
    }

    #[test]
    fn opening_overlap_detection() {
        let rects = vec![
            OpeningRect::new("D01_M010", "门", 0.0, 0.0, 0.9, 2.1),
            OpeningRect::new("D01_M011", "窗", 0.5, 1.0, 1.5, 1.5), // 与门重叠 0.4x1.1
            OpeningRect::new("D01_M012", "窗2", 5.0, 0.0, 1.5, 1.5),
        ];
        let issues = detect_opening_overlaps(&rects, 1e-6);
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].kind, OpeningIssueKind::OpeningOverlap);
        assert!((issues[0].overlap_area_m2.unwrap() - 0.44).abs() < 1e-9);
        assert_eq!(issues[0].measurement_ids, vec!["D01_M010", "D01_M011"]);
    }

    #[test]
    fn wall_crossing_and_collinear_detection() {
        let seg = |id: &str, s: (f64, f64), e: (f64, f64)| WallSegment {
            measurement_id: id.into(),
            label: id.into(),
            start: s,
            end: e,
        };
        // 十字交叉
        let issues = detect_wall_crossings(
            &[
                seg("W1", (0.0, 0.0), (10.0, 0.0)),
                seg("W2", (5.0, -3.0), (5.0, 3.0)),
            ],
            1e-6,
        );
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].kind, OpeningIssueKind::WallCrossing);
        assert_eq!(issues[0].intersection, Some((5.0, 0.0)));
        // T 形相接不报、转角不报
        assert!(
            detect_wall_crossings(
                &[
                    seg("W1", (0.0, 0.0), (10.0, 0.0)),
                    seg("W2", (5.0, 0.0), (5.0, 3.0)),
                    seg("W3", (10.0, 0.0), (10.0, 4.0)),
                ],
                1e-6
            )
            .is_empty()
        );
        // 共线重叠 4m
        let issues = detect_wall_crossings(
            &[
                seg("W1", (0.0, 0.0), (10.0, 0.0)),
                seg("W2", (6.0, 0.0), (14.0, 0.0)),
                seg("W3", (0.0, 1.0), (10.0, 1.0)), // 平行不共线
            ],
            1e-6,
        );
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].kind, OpeningIssueKind::WallCollinearOverlap);
        assert!((issues[0].overlap_length_m.unwrap() - 4.0).abs() < 1e-9);
    }

    #[test]
    fn openings_grouped_by_mounted_thickness_unmounted_separate() {
        let door = meas("D01_M010", MeasureKind::Area, 1.89, "m²", "门洞");
        let win_in = meas("D01_M011", MeasureKind::Area, 2.25, "m²", "内窗洞");
        let win_out = meas("D01_M012", MeasureKind::Area, 3.0, "m²", "未挂载外窗");
        let unknown = meas("D01_M013", MeasureKind::Area, 1.0, "m²", "未指明洞口");
        let grouping = group_openings_by_mounted_thickness(&[
            MountedOpening::mounted(door, 0.12),
            MountedOpening::mounted(win_in, 0.24),
            MountedOpening::unmounted(win_out),
            MountedOpening {
                measurement: unknown,
                wall_thickness_m: None,
                unmounted: false,
            },
        ]);
        assert_eq!(grouping.by_thickness_mm.len(), 2);
        assert!((grouping.area_for_thickness_mm(120) - 1.89).abs() < 1e-9);
        assert!((grouping.area_for_thickness_mm(240) - 2.25).abs() < 1e-9);
        assert_eq!(grouping.unmounted.len(), 1);
        assert!((grouping.unmounted_area_m2() - 3.0).abs() < 1e-9);
        assert_eq!(grouping.unspecified.len(), 1);
    }
}

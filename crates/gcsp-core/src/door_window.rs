//! 门窗按规格以樘计量（用户纠正口径）：
//! - 门/窗结算行按规格（宽mm×高mm，如 `900×2100`）分组，每规格一行，
//!   单位「樘」，公式 = 个数（有个数来源量测时引用其 id 保持追溯）；
//! - 洞口面积**只作扣减量测**（供墙体 m³ / 墙面抹灰 m² 公式扣除），
//!   绝不与樘数相加、也不单独生成 m² 结算行；
//! - 宽度取量测/候选尺寸；平面识别无高度时用占位高度参数
//!   （默认门 2.1m、窗 1.5m，可由工程参数「门高」/「窗高」改，
//!   见 [`DoorWindowOptions::from_parameters`]），占位会在行特征中明示待核对。

use crate::{CalcRow, MeasureKind, MeasurementRecord, ProjectParameter, ReviewStatus, Specialty};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// 门 / 窗 / 未区分的门窗。平面候选能分清时用 Door/Window，
/// 图层只写「门窗」时用 DoorWindow（占位高度按门高取，特征中明示）。
#[derive(
    Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash, Default, PartialOrd, Ord,
)]
pub enum DoorWindowKind {
    Door,
    Window,
    #[default]
    DoorWindow,
}

impl DoorWindowKind {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Door => "门",
            Self::Window => "窗",
            Self::DoorWindow => "门窗",
        }
    }

    /// 由类别/图层标签推断：含「门窗」→ DoorWindow；只含「门」→ Door；
    /// 只含「窗」→ Window；都无 → None。
    pub fn from_label(s: &str) -> Option<Self> {
        let t = s.trim();
        if t.contains("门窗") || t.to_ascii_uppercase().contains("DOORWINDOW") {
            Some(Self::DoorWindow)
        } else if t.contains('门') || t.to_ascii_uppercase().contains("DOOR") {
            Some(Self::Door)
        } else if t.contains('窗') || t.to_ascii_uppercase().contains("WINDOW") {
            Some(Self::Window)
        } else {
            None
        }
    }
}

/// 门窗规格：宽×高（mm）。展示如 `900×2100`。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DoorWindowSpec {
    pub width_mm: u32,
    pub height_mm: u32,
}

impl DoorWindowSpec {
    pub fn label(&self) -> String {
        format!("{}×{}", self.width_mm, self.height_mm)
    }
    /// 单樘洞口面积（m²），仅作墙体/抹灰扣减用。
    pub fn opening_area_m2(&self) -> f64 {
        self.width_mm as f64 / 1000.0 * (self.height_mm as f64 / 1000.0)
    }
}

/// 规格分组选项：占位高度可改（工程参数「门高」/「窗高」优先），
/// 宽/高按模数取整分组（默认 50mm，量测 0.92m 归 900 规格；
/// 设 0 或 1 = 按 mm 精确分组）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DoorWindowOptions {
    /// 门占位高度（m），平面识别无高度时用；默认 2.1
    #[serde(default = "default_door_height_m")]
    pub door_height_m: f64,
    /// 窗占位高度（m）；默认 1.5
    #[serde(default = "default_window_height_m")]
    pub window_height_m: f64,
    /// 未区分门窗的占位高度（m）；默认同门高 2.1
    #[serde(default = "default_door_height_m")]
    pub door_window_height_m: f64,
    /// 宽度分组取整步长（mm）；默认 50
    #[serde(default = "default_round_mm")]
    pub width_round_mm: u32,
    /// 高度分组取整步长（mm）；默认 50
    #[serde(default = "default_round_mm")]
    pub height_round_mm: u32,
    /// 是否按楼层再分行；默认 false = 每规格一行（跨楼层合计）
    #[serde(default)]
    pub group_by_floor: bool,
    /// 生成行专业；默认土建
    #[serde(default)]
    pub specialty: Specialty,
}

fn default_door_height_m() -> f64 {
    2.1
}
fn default_window_height_m() -> f64 {
    1.5
}
fn default_round_mm() -> u32 {
    50
}

impl Default for DoorWindowOptions {
    fn default() -> Self {
        Self {
            door_height_m: default_door_height_m(),
            window_height_m: default_window_height_m(),
            door_window_height_m: default_door_height_m(),
            width_round_mm: default_round_mm(),
            height_round_mm: default_round_mm(),
            group_by_floor: false,
            specialty: Specialty::Civil,
        }
    }
}

impl DoorWindowOptions {
    /// 从工程参数表读占位高度：「门高」/「窗高」（及「门窗高」）为
    /// 正有限数时覆盖默认值，用户改参数即改占位规格。
    pub fn from_parameters(params: &[ProjectParameter]) -> Self {
        let mut opts = Self::default();
        for p in params {
            if !p.value.is_finite() || p.value <= 0.0 {
                continue;
            }
            match p.name.trim() {
                "门高" => opts.door_height_m = p.value,
                "窗高" => opts.window_height_m = p.value,
                "门窗高" => opts.door_window_height_m = p.value,
                _ => {}
            }
        }
        opts
    }

    pub fn placeholder_height_m(&self, kind: DoorWindowKind) -> f64 {
        match kind {
            DoorWindowKind::Door => self.door_height_m,
            DoorWindowKind::Window => self.window_height_m,
            DoorWindowKind::DoorWindow => self.door_window_height_m,
        }
    }
}

/// 一樘/一组同宽门窗的输入（来自量测或几何候选）。
/// `width_m` 为量测宽；`height_m` 为 None 时用占位高度参数。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DoorWindowInput {
    pub kind: DoorWindowKind,
    /// 量测宽（m）
    pub width_m: f64,
    /// 实测/标注高（m）；None = 用占位高度参数（行特征明示待核对）
    #[serde(default)]
    pub height_m: Option<f64>,
    /// 个数（樘）
    #[serde(default = "default_one")]
    pub count: u32,
    #[serde(default)]
    pub floor: String,
    /// 宽度来源量测 id（追溯）
    #[serde(default)]
    pub source_measurement_id: Option<String>,
    #[serde(default)]
    pub source_label: Option<String>,
    /// 个数来源量测 id：公式引用它而非字面个数（追溯到图纸计数）
    #[serde(default)]
    pub count_measurement_id: Option<String>,
    /// 洞口面积量测 id（总面积，Area 类）：只作扣减引用，不进樘公式
    #[serde(default)]
    pub opening_area_measurement_id: Option<String>,
    /// 洞口总面积（m²，与 opening_area_measurement_id 对应或实测合计）；
    /// None 时按规格宽×高×个数推算
    #[serde(default)]
    pub opening_area_m2: Option<f64>,
}

fn default_one() -> u32 {
    1
}

impl DoorWindowInput {
    pub fn new(kind: DoorWindowKind, width_m: f64) -> Self {
        Self {
            kind,
            width_m,
            height_m: None,
            count: 1,
            floor: String::new(),
            source_measurement_id: None,
            source_label: None,
            count_measurement_id: None,
            opening_area_measurement_id: None,
            opening_area_m2: None,
        }
    }

    pub fn with_height(mut self, height_m: f64) -> Self {
        self.height_m = Some(height_m);
        self
    }
    pub fn with_count(mut self, count: u32) -> Self {
        self.count = count;
        self
    }
    pub fn with_floor(mut self, floor: impl Into<String>) -> Self {
        self.floor = floor.into();
        self
    }
    pub fn with_source(
        mut self,
        measurement_id: impl Into<String>,
        label: impl Into<String>,
    ) -> Self {
        self.source_measurement_id = Some(measurement_id.into());
        self.source_label = Some(label.into());
        self
    }
    pub fn with_count_measurement(mut self, measurement_id: impl Into<String>) -> Self {
        self.count_measurement_id = Some(measurement_id.into());
        self
    }
    /// 挂洞口面积扣减量测（总面积 m²）；只作扣减，不改变樘计量。
    pub fn with_opening_area_measurement(
        mut self,
        measurement_id: impl Into<String>,
        total_area_m2: f64,
    ) -> Self {
        self.opening_area_measurement_id = Some(measurement_id.into());
        self.opening_area_m2 = Some(total_area_m2);
        self
    }
}

/// 由一条量测推导门窗输入：
/// - 长度类：宽 = 量测值（unit 为 mm/cm 时换算为 m）；
/// - 面积类：须同时给高度（实测或占位），宽 = 面积/高，
///   且该量测同时记为洞口面积扣减量测；
/// - 数量类：只有个数推不出规格，报错（个数应挂到宽度输入上，
///   见 `with_count_measurement`）。
pub fn input_from_measurement(
    kind: DoorWindowKind,
    meas: &MeasurementRecord,
    height_m: Option<f64>,
) -> Result<DoorWindowInput, String> {
    match meas.kind {
        MeasureKind::Length => {
            let width_m = to_metres(meas.raw_value, &meas.unit);
            Ok(DoorWindowInput {
                height_m,
                ..DoorWindowInput::new(kind, width_m)
                    .with_source(meas.id.clone(), meas.label.clone())
            })
        }
        MeasureKind::Area => {
            let h = height_m
                .filter(|h| h.is_finite() && *h > 0.0)
                .ok_or_else(|| {
                    format!(
                        "洞口面积量测 {} 推导规格需要高度（实测高或占位高度参数）",
                        meas.id
                    )
                })?;
            let width_m = meas.raw_value / h;
            Ok(DoorWindowInput {
                height_m: Some(h),
                ..DoorWindowInput::new(kind, width_m)
                    .with_source(meas.id.clone(), meas.label.clone())
                    .with_opening_area_measurement(meas.id.clone(), meas.raw_value)
            })
        }
        MeasureKind::Count => Err(format!(
            "数量量测 {} 只有个数、推不出规格宽高；请以宽度量测/候选尺寸建输入，再用 with_count_measurement 挂个数",
            meas.id
        )),
    }
}

fn to_metres(value: f64, unit: &str) -> f64 {
    match unit.trim() {
        "mm" => value / 1000.0,
        "cm" => value / 100.0,
        _ => value,
    }
}

/// 一个规格分组（= 一行清单数据）：名称含规格、单位樘、公式=个数、
/// 特征描述含规格与扣减说明。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DoorWindowSpecGroup {
    pub kind: DoorWindowKind,
    pub spec: DoorWindowSpec,
    /// 如「门 900×2100」
    pub name: String,
    /// 恒为「樘」
    pub unit: String,
    /// 公式 = 个数：字面个数或个数来源量测 id 之和，绝不含面积项
    pub formula: String,
    /// 项目特征：规格、计量口径、占位高度提示、洞口面积扣减说明
    pub item_feature: String,
    pub count: u32,
    pub floor: String,
    /// 高度是否来自占位参数（true 时须按门窗表核对）
    pub height_is_placeholder: bool,
    /// 洞口总面积（m²）：只作墙体/抹灰扣减，不计入樘工程量
    pub opening_area_m2: f64,
    /// 洞口面积扣减表达式（量测 id 或 宽×高×个数），供扣洞口公式引用
    pub opening_area_formula: String,
    pub source_measurement_ids: Vec<String>,
    pub source_labels: Vec<String>,
}

impl DoorWindowSpecGroup {
    /// 生成计算行：单位樘、公式=个数、特征含规格；状态待核对
    /// （占位高度/候选推定须人工确认）。
    pub fn build_row(&self, level: u8, specialty: Specialty) -> CalcRow {
        let mut note = format!(
            "{}按规格以樘计量（{}樘）；洞口面积合计 {:.3}m² 仅作墙体/抹灰扣减（{}），不得与樘数相加",
            self.kind.label(),
            self.count,
            self.opening_area_m2,
            self.opening_area_formula
        );
        if self.height_is_placeholder {
            note.push_str("；高度为占位参数，请按门窗表核对后改规格");
        }
        if !self.source_measurement_ids.is_empty() {
            note.push_str(&format!(
                "；来源：{}",
                self.source_measurement_ids.join("、")
            ));
        }
        let mut row = CalcRow::item(
            level,
            specialty,
            "",
            self.name.clone(),
            self.formula.clone(),
            "1",
            self.unit.clone(),
            note,
        );
        row.item_feature = self.item_feature.clone();
        row.floor = self.floor.clone();
        row.source_measurement_id = self.source_measurement_ids.first().cloned();
        row.source_label = if self.source_labels.is_empty() {
            None
        } else {
            Some(self.source_labels.join("；"))
        };
        row.review_status = ReviewStatus::Pending;
        row
    }

    /// 洞口面积扣减量测（Area 类，m²）：喂给 openings 扣洞口 /
    /// rooms 墙面扣洞口公式；它不是结算行，不进清单。
    pub fn to_opening_measurement(
        &self,
        id: impl Into<String>,
        drawing_id: impl Into<String>,
    ) -> MeasurementRecord {
        MeasurementRecord {
            id: id.into(),
            drawing_id: drawing_id.into(),
            layer: String::new(),
            kind: MeasureKind::Area,
            raw_value: self.opening_area_m2,
            unit: "m²".into(),
            label: format!("{} 洞口面积（扣减用，{}樘）", self.name, self.count),
        }
    }
}

fn round_mm(value_m: f64, step_mm: u32) -> u32 {
    let mm = value_m * 1000.0;
    if step_mm <= 1 {
        return mm.round().max(1.0) as u32;
    }
    let step = step_mm as f64;
    ((mm / step).round() * step).max(step) as u32
}

fn fmt_m(mm: u32) -> String {
    let v = mm as f64 / 1000.0;
    if v == v.trunc() {
        format!("{}", v as i64)
    } else {
        // 去掉尾随 0：0.900 -> 0.9
        let s = format!("{v:.3}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

/// 按规格分组：同类别+同规格（+同楼层，若 group_by_floor）合并为一行，
/// 个数相加；结果按类别、宽、高、楼层排序，顺序稳定可审计。
pub fn group_door_window_specs(
    inputs: &[DoorWindowInput],
    opts: &DoorWindowOptions,
) -> Result<Vec<DoorWindowSpecGroup>, String> {
    // 键: (类别, 宽mm, 高mm, 楼层)
    type Key = (DoorWindowKind, u32, u32, String);
    struct Acc {
        count: u32,
        formula_terms: Vec<String>,
        opening_area_m2: f64,
        opening_terms: Vec<String>,
        height_is_placeholder: bool,
        source_ids: Vec<String>,
        source_labels: Vec<String>,
    }
    let mut map: BTreeMap<Key, Acc> = BTreeMap::new();

    for (i, input) in inputs.iter().enumerate() {
        if !input.width_m.is_finite() || input.width_m <= 0.0 || input.width_m > 20.0 {
            return Err(format!(
                "第{}条{}输入宽度无效（{}m），须为 0~20m 的量测宽",
                i + 1,
                input.kind.label(),
                input.width_m
            ));
        }
        if input.count == 0 {
            return Err(format!("第{}条{}输入个数为 0", i + 1, input.kind.label()));
        }
        let (height_m, placeholder) = match input.height_m {
            Some(h) if h.is_finite() && h > 0.0 && h <= 10.0 => (h, false),
            Some(h) => {
                return Err(format!(
                    "第{}条{}输入高度无效（{h}m），须为 0~10m",
                    i + 1,
                    input.kind.label()
                ));
            }
            None => (opts.placeholder_height_m(input.kind), true),
        };
        if !height_m.is_finite() || height_m <= 0.0 {
            return Err(format!(
                "{}占位高度参数无效（{height_m}m），请改工程参数「{}高」",
                input.kind.label(),
                input.kind.label()
            ));
        }
        let spec = DoorWindowSpec {
            width_mm: round_mm(input.width_m, opts.width_round_mm),
            height_mm: round_mm(height_m, opts.height_round_mm),
        };
        let floor = if opts.group_by_floor {
            input.floor.trim().to_string()
        } else {
            String::new()
        };
        let acc = map
            .entry((input.kind, spec.width_mm, spec.height_mm, floor))
            .or_insert_with(|| Acc {
                count: 0,
                formula_terms: Vec::new(),
                opening_area_m2: 0.0,
                opening_terms: Vec::new(),
                height_is_placeholder: false,
                source_ids: Vec::new(),
                source_labels: Vec::new(),
            });
        acc.count += input.count;
        acc.height_is_placeholder |= placeholder;
        // 公式 = 个数：有个数量测引用 id，否则字面个数；永不加面积
        match &input.count_measurement_id {
            Some(id) if !id.trim().is_empty() => {
                acc.formula_terms
                    .push(format!("{}[{}樘数]", id.trim(), input.kind.label()));
            }
            _ => acc.formula_terms.push(format!("{}[樘数]", input.count)),
        }
        // 洞口面积：只作扣减。实测总面积优先，否则规格宽×高×个数推算
        let area = input
            .opening_area_m2
            .filter(|a| a.is_finite() && *a >= 0.0)
            .unwrap_or_else(|| spec.opening_area_m2() * input.count as f64);
        acc.opening_area_m2 += area;
        match &input.opening_area_measurement_id {
            Some(id) if !id.trim().is_empty() => {
                acc.opening_terms
                    .push(format!("{}[洞口面积扣减]", id.trim()));
            }
            _ => acc.opening_terms.push(format!(
                "{}*{}*{}[洞口面积扣减]",
                fmt_m(spec.width_mm),
                fmt_m(spec.height_mm),
                input.count
            )),
        }
        if let Some(id) = &input.source_measurement_id {
            if !id.trim().is_empty() && !acc.source_ids.contains(id) {
                acc.source_ids.push(id.clone());
            }
        }
        if let Some(label) = &input.source_label {
            if !label.trim().is_empty() && !acc.source_labels.contains(label) {
                acc.source_labels.push(label.clone());
            }
        }
    }

    Ok(map
        .into_iter()
        .map(|((kind, width_mm, height_mm, floor), acc)| {
            let spec = DoorWindowSpec {
                width_mm,
                height_mm,
            };
            let name = format!("{} {}", kind.label(), spec.label());
            let mut feature = format!(
                "规格{}mm（宽×高），按樘计量；单樘洞口面积{:.3}m²仅作墙体/抹灰扣减，不计入工程量",
                spec.label(),
                spec.opening_area_m2()
            );
            if acc.height_is_placeholder {
                feature.push_str(&format!(
                    "；高度{}mm为占位参数，请按门窗表核对",
                    spec.height_mm
                ));
            }
            DoorWindowSpecGroup {
                kind,
                spec,
                name,
                unit: "樘".into(),
                formula: acc.formula_terms.join("+"),
                item_feature: feature,
                count: acc.count,
                floor,
                height_is_placeholder: acc.height_is_placeholder,
                opening_area_m2: acc.opening_area_m2,
                opening_area_formula: acc.opening_terms.join("+"),
                source_measurement_ids: acc.source_ids,
                source_labels: acc.source_labels,
            }
        })
        .collect())
}

/// 一步生成门窗规格计算行（每规格一行，单位樘）。
pub fn build_door_window_rows(
    level: u8,
    inputs: &[DoorWindowInput],
    opts: &DoorWindowOptions,
) -> Result<Vec<CalcRow>, String> {
    Ok(group_door_window_specs(inputs, opts)?
        .iter()
        .map(|g| g.build_row(level, opts.specialty))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ProjectDoc, evaluate_tree};

    #[test]
    fn groups_by_spec_count_formula_unit_feature() {
        let inputs = vec![
            DoorWindowInput::new(DoorWindowKind::Door, 0.9).with_source("D01_M010", "门宽"),
            DoorWindowInput::new(DoorWindowKind::Door, 0.92), // 50mm 取整归 900 规格
            DoorWindowInput::new(DoorWindowKind::Door, 1.0).with_count(2),
            DoorWindowInput::new(DoorWindowKind::Window, 1.5),
            DoorWindowInput::new(DoorWindowKind::Window, 1.5).with_height(1.8),
        ];
        let groups = group_door_window_specs(&inputs, &DoorWindowOptions::default()).unwrap();
        assert_eq!(groups.len(), 4, "{groups:?}");
        let door900 = groups.iter().find(|g| g.name == "门 900×2100").unwrap();
        assert_eq!(door900.count, 2);
        assert_eq!(door900.unit, "樘");
        assert_eq!(door900.formula, "1[樘数]+1[樘数]");
        assert!(door900.height_is_placeholder, "门高占位 2.1");
        assert!(door900.item_feature.contains("规格900×2100mm"));
        assert!(door900.item_feature.contains("按樘计量"));
        assert!(door900.item_feature.contains("仅作墙体/抹灰扣减"));
        assert!(door900.item_feature.contains("占位参数"));
        assert!((door900.opening_area_m2 - 0.9 * 2.1 * 2.0).abs() < 1e-9);
        assert_eq!(
            door900.opening_area_formula,
            "0.9*2.1*1[洞口面积扣减]+0.9*2.1*1[洞口面积扣减]"
        );
        let door1000 = groups.iter().find(|g| g.name == "门 1000×2100").unwrap();
        assert_eq!(door1000.count, 2);
        assert_eq!(door1000.formula, "2[樘数]");
        // 窗占位高 1.5；实测高 1.8 单独成规格且非占位
        let win1500 = groups.iter().find(|g| g.name == "窗 1500×1500").unwrap();
        assert!(win1500.height_is_placeholder);
        let win1800 = groups.iter().find(|g| g.name == "窗 1500×1800").unwrap();
        assert!(!win1800.height_is_placeholder);

        // 行可求值：公式=个数，单位樘；洞口面积只在备注/特征作扣减说明
        let rows = build_door_window_rows(2, &inputs, &DoorWindowOptions::default()).unwrap();
        assert!(rows.iter().all(|r| r.unit == "樘"));
        assert!(rows.iter().all(|r| !r.formula.contains('*')));
        let doc = ProjectDoc {
            rows,
            ..Default::default()
        };
        let evals = evaluate_tree(&doc);
        let total: f64 = evals.iter().map(|e| e.subtotal.clone().unwrap()).sum();
        assert_eq!(total, 6.0, "2+2+1+1 樘");
    }

    #[test]
    fn placeholder_height_from_parameters_and_options() {
        let params = vec![
            ProjectParameter::new("门高", 2.4, "m"),
            ProjectParameter::new("窗高", 1.2, "m"),
            ProjectParameter::new("层高", 3.0, "m"),
        ];
        let opts = DoorWindowOptions::from_parameters(&params);
        let groups = group_door_window_specs(
            &[
                DoorWindowInput::new(DoorWindowKind::Door, 0.9),
                DoorWindowInput::new(DoorWindowKind::Window, 1.5),
            ],
            &opts,
        )
        .unwrap();
        assert!(groups.iter().any(|g| g.name == "门 900×2400"));
        assert!(groups.iter().any(|g| g.name == "窗 1500×1200"));
        // 精确分组（步长 1mm）：0.92 不再归 900
        let exact = DoorWindowOptions {
            width_round_mm: 1,
            height_round_mm: 1,
            ..Default::default()
        };
        let groups =
            group_door_window_specs(&[DoorWindowInput::new(DoorWindowKind::Door, 0.92)], &exact)
                .unwrap();
        assert_eq!(groups[0].name, "门 920×2100");
    }

    #[test]
    fn derive_from_measurements_and_count_traceability() {
        let width = MeasurementRecord {
            id: "D01_M010".into(),
            drawing_id: "D01".into(),
            layer: "DOOR".into(),
            kind: MeasureKind::Length,
            raw_value: 900.0,
            unit: "mm".into(),
            label: "门宽".into(),
        };
        let mut input = input_from_measurement(DoorWindowKind::Door, &width, None).unwrap();
        assert!((input.width_m - 0.9).abs() < 1e-9, "mm 换算");
        input = input.with_count(3).with_count_measurement("D01_M011");
        let groups = group_door_window_specs(&[input], &DoorWindowOptions::default()).unwrap();
        assert_eq!(groups[0].formula, "D01_M011[门樘数]", "公式引用个数量测");
        assert_eq!(groups[0].source_measurement_ids, vec!["D01_M010"]);

        // 面积量测 + 高度推宽，且面积记为扣减量测
        let area = MeasurementRecord {
            id: "D01_M020".into(),
            drawing_id: "D01".into(),
            layer: "WINDOW".into(),
            kind: MeasureKind::Area,
            raw_value: 2.25,
            unit: "m²".into(),
            label: "窗洞口".into(),
        };
        let input = input_from_measurement(DoorWindowKind::Window, &area, Some(1.5)).unwrap();
        assert!((input.width_m - 1.5).abs() < 1e-9);
        let groups = group_door_window_specs(&[input], &DoorWindowOptions::default()).unwrap();
        assert_eq!(groups[0].name, "窗 1500×1500");
        assert_eq!(groups[0].opening_area_formula, "D01_M020[洞口面积扣减]");
        assert!((groups[0].opening_area_m2 - 2.25).abs() < 1e-9);
        // 面积无高度、数量类都推不出规格
        assert!(input_from_measurement(DoorWindowKind::Window, &area, None).is_err());
        let count = MeasurementRecord {
            kind: MeasureKind::Count,
            raw_value: 3.0,
            unit: "樘".into(),
            ..area.clone()
        };
        assert!(input_from_measurement(DoorWindowKind::Door, &count, None).is_err());

        // 洞口扣减量测：Area/m²，标签明示扣减用
        let m = groups[0].to_opening_measurement("D01_M099", "D01");
        assert_eq!(m.kind, MeasureKind::Area);
        assert_eq!(m.unit, "m²");
        assert!(m.label.contains("扣减用"));
    }

    #[test]
    fn group_by_floor_and_validation() {
        let inputs = vec![
            DoorWindowInput::new(DoorWindowKind::Door, 0.9).with_floor("一层"),
            DoorWindowInput::new(DoorWindowKind::Door, 0.9).with_floor("二层"),
        ];
        let merged = group_door_window_specs(&inputs, &DoorWindowOptions::default()).unwrap();
        assert_eq!(merged.len(), 1, "默认每规格一行跨楼层合计");
        assert_eq!(merged[0].count, 2);
        let split = group_door_window_specs(
            &inputs,
            &DoorWindowOptions {
                group_by_floor: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(split.len(), 2);
        assert!(split.iter().all(|g| !g.floor.is_empty()));

        assert!(
            group_door_window_specs(
                &[DoorWindowInput::new(DoorWindowKind::Door, 0.0)],
                &DoorWindowOptions::default()
            )
            .is_err()
        );
        assert!(
            group_door_window_specs(
                &[DoorWindowInput::new(DoorWindowKind::Door, 0.9).with_count(0)],
                &DoorWindowOptions::default()
            )
            .is_err()
        );
        assert_eq!(
            DoorWindowKind::from_label("门窗图层"),
            Some(DoorWindowKind::DoorWindow)
        );
        assert_eq!(
            DoorWindowKind::from_label("DOOR"),
            Some(DoorWindowKind::Door)
        );
        assert_eq!(DoorWindowKind::from_label("WALL"), None);
    }
}

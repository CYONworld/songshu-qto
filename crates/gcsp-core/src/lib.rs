pub mod auto_takeoff;
pub mod check;
pub mod diff;
pub mod door_window;
pub mod feedback;
pub mod fill;
pub mod formula;
pub mod openings;
pub mod package;
pub mod params;
pub mod rooms;
pub mod sheets;
pub mod storey_height;
pub mod summary;
pub mod table_layout;
pub mod templates;

pub use auto_takeoff::{
    AUTO_TAKEOFF_MARK, AutoBeamInput, AutoColumnInput, AutoDoorWindowInput, AutoRoomInput,
    AutoTakeoffInput, AutoTakeoffOutput, AutoTakeoffParams, AutoTieColumnInput, AutoWallInput,
    ClearAutoRowsResult, DEFAULT_SHAFT_AREA_THRESHOLD_M2, GROUP_DIFF_ROUNDING_TOL_M3,
    LEGACY_COMPONENT_MARK, LEGACY_GEO_MARK, SegmentDeductionDetail, SegmentRefillCandidate,
    SegmentRefillValidation, WallMaterial, apply_auto_takeoff, apportion_deduction_by_length,
    auto_takeoff_mark_prefix, build_auto_takeoff, clear_all_auto_takeoff_rows,
    clear_auto_takeoff_rows, clear_auto_takeoff_rows_scoped,
    distribute_column_overlap_deduction_by_length, expand_split_segment_leaves,
    is_auto_takeoff_row, refill_segment_state, validate_segment_refill,
    validate_split_segment_refill,
};
pub use check::{Issue, IssueKind, IssueSeverity, check_project};
pub use diff::{
    AffectedRow, DIFF_REPORT_TOP_LIMIT, DiffKind, DiffRecord, DiffReportSummary, DiffTopChange,
    DrawingDiffSummary, MAX_DIFF_RECORDS, MeasurementDiff, apply_measurement_diff,
    apply_measurement_diff_at, diff_measurements, diff_report_markdown, diff_report_summary,
};
pub use door_window::{
    DoorWindowInput, DoorWindowKind, DoorWindowOptions, DoorWindowScheduleEntry, DoorWindowSpec,
    DoorWindowSpecGroup, build_door_window_rows, group_door_window_specs,
    input_from_measurement as door_window_input_from_measurement, match_door_window_schedule,
    parse_door_window_code, parse_door_window_schedule, parse_door_window_schedule_entries,
};
pub use feedback::{
    CandidateFeedback, CandidateKind, DEFAULT_CHECK_THRESHOLD, FeedbackStats, FeedbackStore,
    MAX_CHECK_THRESHOLD, MAX_FEEDBACK_RECORDS, MAX_THRESHOLD_SHIFT, MIN_CHECK_THRESHOLD,
    MIN_FEEDBACK_SAMPLES, adjust_threshold, should_default_check,
};
pub use fill::{FillColumn, fill_values, fill_values_for};
pub use openings::{
    MountedOpening, OpeningGrouping, OpeningIssue, OpeningIssueKind, OpeningRect,
    WallDeductionOptions, WallFormulaResult, WallSegment, build_wall_deduction_formula,
    build_wall_row, detect_opening_overlaps, detect_wall_crossings,
    group_openings_by_mounted_thickness,
};
pub use package::{
    MergeStrategy, PACKAGE_FORMAT_VERSION, PACKAGE_KIND, PackageConflict, PackageConflictKind,
    PackageMergeOutcome, ProjectPackage, export_package, merge_package, package_conflicts,
    package_row_id,
};
pub use params::{
    ProjectParameter, constants_csv, default_parameters, parameter_vars, validate_parameter_name,
    validate_parameters,
};
pub use rooms::{
    ROOM_COVERAGE_WARN_THRESHOLD, ROOM_ROW_FLOOR, ROOM_ROW_SKIRTING, ROOM_ROW_WALL,
    RoomCoverageCheck, RoomLinkInput, RoomRowKind, RoomRowsResult, build_room_rows,
    check_room_coverage, is_room_linked_row, is_room_name_noise, room_coverage_warning,
};
pub use sheets::{CalcFolder, CalcSheet, DEFAULT_SHEET_ID};
pub use storey_height::{
    StoreyHeightEntry, building_tag_in_text, parse_floor_label, parse_storey_height_table,
    parse_storey_heights_from_text, storey_height_candidates_for_floor, storey_height_for_floor,
    storey_height_for_floor_label,
};
pub use summary::{
    ProjectSummary, SummaryCache, SummaryDimension, SummaryEntry, UNASSIGNED_FLOOR,
    UnassignedMaterialTotals, row_floor, summarize, summarize_all, summarize_by_floor,
    summarize_by_list_item, summarize_by_specialty, summarize_sheet, summary_content_hash,
    unassigned_material_totals, unassigned_material_totals_with_evals, unassigned_material_warning,
};
pub use templates::{
    CustomTemplate, TemplateField, TemplateMeta, TemplateParam, parse_params_from_formula,
    render_custom_template,
};

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash, Default)]
pub enum Specialty {
    #[default]
    Civil,
    Mep,
    Decoration,
    Rebar,
}

impl Specialty {
    pub fn label(&self) -> &'static str {
        match self {
            Specialty::Civil => "土建",
            Specialty::Mep => "水电",
            Specialty::Decoration => "装修",
            Specialty::Rebar => "钢筋",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum RowKind {
    Group,
    Item,
}

/// 计算行核对状态（持久化到 .gcsp；旧文件无此字段时默认「待核对」）。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash, Default)]
pub enum ReviewStatus {
    /// 已核对：人工确认无误
    Verified,
    /// 待核对：尚未确认（旧文件/新行默认值）
    #[default]
    Pending,
    /// 手动覆盖：公式被人工改过，不再与图纸量测自动同步
    ManualOverride,
    /// 错误：公式求值失败（通常由 check/evaluate 动态判定后写入或展示）
    Error,
    /// 仅公式可推导：无图纸来源，完全靠公式（如向导/自定义模板生成）
    FormulaOnly,
}

impl ReviewStatus {
    pub fn label(&self) -> &'static str {
        match self {
            ReviewStatus::Verified => "已核对",
            ReviewStatus::Pending => "待核对",
            ReviewStatus::ManualOverride => "手动覆盖",
            ReviewStatus::Error => "错误",
            ReviewStatus::FormulaOnly => "仅公式可推导",
        }
    }

    pub fn from_label(s: &str) -> Option<Self> {
        match s.trim() {
            "已核对" => Some(ReviewStatus::Verified),
            "待核对" => Some(ReviewStatus::Pending),
            "手动覆盖" | "人工覆盖" => Some(ReviewStatus::ManualOverride),
            "错误" => Some(ReviewStatus::Error),
            "仅公式可推导" => Some(ReviewStatus::FormulaOnly),
            _ => None,
        }
    }

    pub fn all() -> [ReviewStatus; 5] {
        [
            ReviewStatus::Verified,
            ReviewStatus::Pending,
            ReviewStatus::ManualOverride,
            ReviewStatus::Error,
            ReviewStatus::FormulaOnly,
        ]
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum MeasureKind {
    #[default]
    Length,
    Area,
    Count,
}

impl MeasureKind {
    pub fn label(&self) -> &'static str {
        match self {
            MeasureKind::Length => "长度",
            MeasureKind::Area => "面积",
            MeasureKind::Count => "数量",
        }
    }
}

/// 持久化保存到 .gcsp 的量测来源记录（可重算、可追溯）
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct MeasurementRecord {
    pub id: String,         // 例如 "D01_M001"，同时作为公式稳定引用变量
    pub drawing_id: String, // 例如 "D01"
    pub layer: String,
    pub kind: MeasureKind,
    pub raw_value: f64, // 已按图纸单位换算后的数值
    pub unit: String,
    pub label: String, // 可读来源说明，例如 "D01 / ROOM / 闭合#1 / 面积"
}

/// 持久化二维图纸快照（序列化进 .gcsp，跨电脑/重开完整恢复）
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct SavedCadDrawing {
    pub id: String,
    pub name: String,
    pub source_sha256: String,
    pub unit_mm_to_m: bool,
    pub payload_json: String, // 由 gcsp-cad 序列化的 CadDocument JSON，解耦依赖
    /// 楼栋（如 "1#楼"），旧文件默认空
    #[serde(default)]
    pub building: String,
    /// 楼层（如 "一层" / "B1"）
    #[serde(default)]
    pub floor: String,
    /// 专业（如 "建筑" / "结构" / "给排水"）
    #[serde(default)]
    pub discipline: String,
    /// 图号（如 "建施-101"）
    #[serde(default)]
    pub sheet_no: String,
    /// 版本/版次（如 "A" / "第2版"）
    #[serde(default)]
    pub revision: String,
    /// 本图纸的分幅清单（评审步骤7：图框分幅/聚类/框选，每幅含
    /// 楼层与层高）；分幅属于具体图纸，随该图纸存入 .gcsp，
    /// 重开工程/切回该图纸时恢复，不与其他图纸串幅。旧文件默认空。
    #[serde(default)]
    pub sheet_scopes: Vec<SheetScopeRecord>,
    /// 当前选定分幅下标（None=整图算量），随工程保存一并恢复；
    /// 旧文件默认 None。恢复时须校验下标在 sheet_scopes 范围内。
    #[serde(default)]
    pub active_sheet_scope: Option<usize>,
    /// beta.35 框选忽略区（图框内索引图/表格区，原始坐标
    /// [min_x,min_y,max_x,max_y]）：区内构件/标注不识别不算量，
    /// 随图纸存入 .gcsp。旧文件默认空。
    #[serde(default)]
    pub ignore_zones: Vec<[f64; 4]>,
}

/// 一条分幅记录（随所属图纸存入 .gcsp，见 SavedCadDrawing.sheet_scopes）。
/// 与 gcsp-cad 的 SheetScope 一一对应；core 不依赖 cad，故 source 存
/// 中文来源标签（"图框分幅"/"自动聚类"/"框选"，同 LayerAssignmentRecord
/// 以中文类别名解耦的先例），由 app 层在两者间转换。
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct SheetScopeRecord {
    #[serde(default)]
    pub name: String,
    /// 图纸原始坐标范围 (min_x, min_y, max_x, max_y)
    #[serde(default)]
    pub bounds: (f64, f64, f64, f64),
    /// 该幅指定楼层（如 "1F"），空=未指定，沿用图纸楼层
    #[serde(default)]
    pub floor: String,
    /// 该幅指定层高（米），None=沿用工程参数层高
    #[serde(default)]
    pub storey_height_m: Option<f64>,
    /// 该幅同型楼层件数（标准层，beta.29 A4），None=1 层；
    /// 生成时传 AutoTakeoffParams.floor_count。旧文件默认 None。
    #[serde(default)]
    pub floor_count: Option<u32>,
    /// 来源标签："图框分幅" / "自动聚类" / "框选"
    #[serde(default)]
    pub source: String,
}

impl SavedCadDrawing {
    /// 一行可读标识：楼栋/楼层/专业/图号/版本中非空部分以 " / " 连接，全空时回退到 name。
    pub fn meta_label(&self) -> String {
        let parts: Vec<&str> = [
            self.building.trim(),
            self.floor.trim(),
            self.discipline.trim(),
            self.sheet_no.trim(),
            self.revision.trim(),
        ]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect();
        if parts.is_empty() {
            self.name.clone()
        } else {
            parts.join(" / ")
        }
    }
}

/// 图层/图块 → 构件类别 → 清单项 映射规则（持久化到 .gcsp 的 ProjectDoc.mappings）。
/// 全部字段可编辑；重导/批量生成计算行时按图层名、图块名匹配（均支持 `*` 通配）。
/// 旧工程字段名 `block_name` / `component` 经 serde alias 读入
/// `block_pattern` / `category`。
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct MappingRule {
    #[serde(default)]
    pub id: String,
    /// 图层名模式，`*` 为通配，空 = 任意图层；大小写不敏感
    #[serde(default)]
    pub layer_pattern: String,
    /// 图块名模式，`*` 为通配，空 = 不限图块；大小写不敏感（旧名 block_name）
    #[serde(default, alias = "block_name")]
    pub block_pattern: String,
    /// 构件类别，如 "墙" / "柱" / "梁" / "门窗"（旧名 component）
    #[serde(default, alias = "component")]
    pub category: String,
    #[serde(default)]
    pub specialty: Specialty,
    /// 目标清单项名称，如 "砌体墙工程量"
    #[serde(default)]
    pub item_name: String,
    /// 目标清单项单位，如 "m³" / "m²" / "樘"
    #[serde(default)]
    pub unit: String,
    /// 公式模板，占位符 `{LEN}` 长度 / `{AREA}` 面积 / `{COUNT}` 数量
    /// （兼容旧 `{value}` / `{测量值}` / `{id}` 与中文 `{长度}`/`{面积}`/`{数量}`）；
    /// 空 = 直接取主量测值。`[注释]` 原样保留进生成公式。
    #[serde(default)]
    pub formula_template: String,
    #[serde(default)]
    pub note: String,
}

impl MappingRule {
    pub fn matches(&self, layer: &str, block_name: Option<&str>) -> bool {
        if !wildcard_match(&self.layer_pattern, layer) {
            return false;
        }
        if self.block_pattern.trim().is_empty() {
            return true;
        }
        match block_name {
            Some(b) => wildcard_match(&self.block_pattern, b),
            None => false,
        }
    }

    /// 把公式模板占位符替换为量测变量 id（如 "D01_M001"），保持可追溯引用；
    /// 未知占位原样保留。空模板直接返回该 id。
    pub fn render_formula(&self, measurement_id: &str) -> String {
        let t = self.formula_template.trim();
        if t.is_empty() {
            return measurement_id.to_string();
        }
        formula::replace_placeholders(t, |name| {
            if mapping_placeholder_kind(name).is_some() {
                Some(measurement_id.to_string())
            } else {
                None
            }
        })
    }

    /// 按量测类型渲染：与量测 kind 对应的占位（及 `{value}`/`{id}`）替换为
    /// 量测变量 id。beta.19 评审：占位符类型与量测不匹配（如墙闭合环
    /// 面积量测套 {LEN}）直接报错，不再替换成 0 生成假行。
    pub fn render_formula_for(&self, meas: &MeasurementRecord) -> Result<String, String> {
        let t = self.formula_template.trim();
        if t.is_empty() {
            return Ok(meas.id.clone());
        }
        let mut mismatch: Option<String> = None;
        let rendered = formula::replace_placeholders(t, |name| {
            match mapping_placeholder_kind(name) {
                Some(MappingPlaceholder::Value) => Some(meas.id.clone()),
                Some(kind) if kind.matches(meas.kind) => Some(meas.id.clone()),
                Some(kind) => {
                    if mismatch.is_none() {
                        mismatch = Some(format!(
                            "映射[{}]占位符 {{{}}} 需要{}量测，但来源「{}」是{}量测，未生成（不以 0 代替）",
                            self.layer_pattern,
                            name,
                            kind.label(),
                            meas.label,
                            meas.kind.label(),
                        ));
                    }
                    Some("0".to_string())
                }
                None => None,
            }
        });
        match mismatch {
            Some(e) => Err(e),
            None => Ok(rendered),
        }
    }

    /// 按本映射 + 一条量测生成计算行（带来源追溯，状态待核对）。
    /// 占位符类型不匹配时 Err，调用方须提示用户、不建行。
    pub fn build_row(&self, level: u8, meas: &MeasurementRecord) -> Result<CalcRow, String> {
        let name = if !self.item_name.trim().is_empty() {
            self.item_name.trim().to_string()
        } else if !self.category.trim().is_empty() {
            self.category.trim().to_string()
        } else {
            meas.label.clone()
        };
        // 单位为空时先按结算口径推断（墙/柱/梁 m³、门窗樘、
        // 抹灰/地面/墙面 m²），不得直接回退量测单位——墙面积量测
        // 回退会生成「砌体墙 m²」假结算行（beta.31 核查）；
        // 推断不出才回退量测单位。
        let unit = if self.unit.trim().is_empty() {
            settlement_unit_for(&self.category, &name)
                .map(str::to_string)
                .unwrap_or_else(|| meas.unit.clone())
        } else {
            self.unit.clone()
        };
        let mut row = CalcRow::item_from_measurement(
            level,
            self.specialty,
            name,
            self.render_formula_for(meas)?,
            unit,
            self.note.clone(),
            meas,
        );
        row.review_status = ReviewStatus::Pending;
        Ok(row)
    }

    /// 以聚合量（总长/总面积/数量）代入公式模板，见 [`apply_mapping_formula`]。
    pub fn apply_formula(&self, len: f64, area: f64, count: f64) -> String {
        apply_mapping_formula(self, len, area, count)
    }

    /// 校验本规则，见 [`validate_mapping`]。
    pub fn validate(&self) -> Result<(), String> {
        validate_mapping(self)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MappingPlaceholder {
    Len,
    Area,
    Count,
    /// 旧占位 {value}/{测量值}/{id}：主量测值
    Value,
}

impl MappingPlaceholder {
    fn label(&self) -> &'static str {
        match self {
            MappingPlaceholder::Len => "长度",
            MappingPlaceholder::Area => "面积",
            MappingPlaceholder::Count => "数量",
            MappingPlaceholder::Value => "主量测值",
        }
    }

    fn matches(&self, kind: MeasureKind) -> bool {
        matches!(
            (self, kind),
            (MappingPlaceholder::Len, MeasureKind::Length)
                | (MappingPlaceholder::Area, MeasureKind::Area)
                | (MappingPlaceholder::Count, MeasureKind::Count)
        )
    }
}

fn mapping_placeholder_kind(name: &str) -> Option<MappingPlaceholder> {
    match name.to_ascii_uppercase().as_str() {
        "LEN" | "长度" => Some(MappingPlaceholder::Len),
        "AREA" | "面积" => Some(MappingPlaceholder::Area),
        "COUNT" | "数量" | "个数" => Some(MappingPlaceholder::Count),
        "VALUE" | "ID" | "测量值" => Some(MappingPlaceholder::Value),
        _ => None,
    }
}

/// 数值格式化为公式字面量：整数不带小数点，负数加括号防与前置运算符粘连，
/// 非有限值（NaN/∞）回退 "0"。
fn format_quantity(v: f64) -> String {
    if !v.is_finite() || v == 0.0 {
        return "0".to_string();
    }
    if v < 0.0 {
        format!("({v})")
    } else {
        format!("{v}")
    }
}

/// 把聚合量代入映射公式模板：`{LEN}`←len、`{AREA}`←area、`{COUNT}`←count
/// （大小写不敏感，兼容 `{长度}`/`{面积}`/`{数量}`）；旧占位
/// `{value}`/`{测量值}`/`{id}` 代入主量测值（len/area/count 中第一个非零者）。
/// 空模板直接返回主量测值。未知占位原样保留（由 [`validate_mapping`] 报错），
/// `[注释]` 原样保留，生成公式可审计。
pub fn apply_mapping_formula(rule: &MappingRule, len: f64, area: f64, count: f64) -> String {
    let main = [len, area, count]
        .into_iter()
        .find(|v| v.is_finite() && *v != 0.0)
        .unwrap_or(0.0);
    let t = rule.formula_template.trim();
    if t.is_empty() {
        return format_quantity(main);
    }
    formula::replace_placeholders(t, |name| match mapping_placeholder_kind(name) {
        Some(MappingPlaceholder::Len) => Some(format_quantity(len)),
        Some(MappingPlaceholder::Area) => Some(format_quantity(area)),
        Some(MappingPlaceholder::Count) => Some(format_quantity(count)),
        Some(MappingPlaceholder::Value) => Some(format_quantity(main)),
        None => None,
    })
}

/// 单位写法归一：`㎡/m2/平方米`→`m²`、`㎥/m3/立方米`→`m³`，其余去空白原样。
pub fn normalize_unit(unit: &str) -> String {
    match unit.trim() {
        "㎡" | "m2" | "M2" | "平方米" => "m²".into(),
        "㎥" | "m3" | "M3" | "立方米" => "m³".into(),
        other => other.to_string(),
    }
}

/// 结算单位口径（用户纠正）：墙/柱/梁按体积 `m³`，门窗按规格以 `樘`，
/// 抹灰/模板（接触面积）/地面/墙面/天棚按面积 `m²`。
/// 由类别 + 清单项名推断应有单位；推断不出（钢筋、水电等）返回 None 不强制。
/// 名称中「扣门窗」等扣减语不算门窗项；过梁/圈梁/构造柱按 m³；
/// 梁/柱纵筋、箍筋等钢筋项不强制（kg）。
pub fn settlement_unit_for(category: &str, item_name: &str) -> Option<&'static str> {
    let cat = category.trim();
    let item = item_name.trim();
    let item_clean = item
        .replace("扣门窗洞口", "")
        .replace("扣门窗", "")
        .replace("扣洞口", "");
    // 长度类中间量（墙长/地面周长等）不是结算行，不强制
    if ["长度", "周长", "墙长", "梁长", "柱高"]
        .iter()
        .any(|k| item_clean.contains(k))
    {
        return None;
    }
    if cat.contains("钢筋")
        || item_clean.contains("纵筋")
        || item_clean.contains("箍筋")
        || item_clean.contains("钢筋工程")
    {
        return None;
    }
    if item_clean.contains("过梁") || item_clean.contains("圈梁") || item_clean.contains("构造柱")
    {
        return Some("m³");
    }
    // 踢脚在本应用按面积 m² 结算（房间联动行口径）；「踢脚线长度」
    // 等长度中间量已在上方长度类豁免，不受此条影响
    let area_item = ["抹灰", "墙面", "地面", "天棚", "吊顶", "踢脚"]
        .iter()
        .any(|k| item_clean.contains(k))
        || (item_clean.contains("模板")
            && (cat.contains("模板")
                || item_clean.contains("接触面积")
                || item_clean.contains("模板工程")));
    let area_cat = ["抹灰", "墙面", "地面", "天棚", "吊顶", "踢脚", "模板"]
        .iter()
        .any(|k| cat.contains(k));
    if area_item || area_cat {
        return Some("m²");
    }
    let door_window = cat.contains('门')
        || cat.contains('窗')
        || ((item_clean.contains('门') || item_clean.contains('窗'))
            && !item_clean.contains("砌体")
            && !item_clean.contains("墙体")
            && !item_clean.contains("混凝土"));
    if door_window {
        return Some("樘");
    }
    if cat.contains('墙')
        || cat.contains('柱')
        || cat.contains('梁')
        || item_clean.contains('墙')
        || item_clean.contains('柱')
        || item_clean.contains('梁')
    {
        return Some("m³");
    }
    None
}

/// 默认映射规则（新建工程/旧工程补齐用，顺序即匹配优先级：
/// 抹灰/模板/地面等面积项在前，避免「墙面抹灰」图层被墙规则截走）。
/// 口径：墙/柱/梁 m³、门窗 `{COUNT}` 樘（不混加面积，洞口面积只作
/// 扣减量测）、抹灰/模板/地面 m² 并在名称/备注中区分。
pub fn default_mappings() -> Vec<MappingRule> {
    let rule = |id: &str,
                layer: &str,
                category: &str,
                item: &str,
                unit: &str,
                formula: &str,
                note: &str,
                specialty: Specialty| MappingRule {
        id: id.into(),
        layer_pattern: layer.into(),
        block_pattern: String::new(),
        category: category.into(),
        specialty,
        item_name: item.into(),
        unit: unit.into(),
        formula_template: formula.into(),
        note: note.into(),
    };
    let dw_note = "门窗按规格（宽×高mm）以樘计量，公式只用{COUNT}个数；洞口面积只作墙体/抹灰扣减量测，不得混加面积";
    vec![
        rule(
            "DEFAULT-抹灰",
            "*抹灰*",
            "墙面抹灰",
            "墙面抹灰/涂料（墙面面积）",
            "m²",
            "{AREA}[墙面净面积]",
            "抹灰/涂料按墙面面积 m² 结算，非墙体体积；洞口面积须扣除",
            Specialty::Decoration,
        ),
        rule(
            "DEFAULT-模板",
            "*模板*",
            "模板",
            "柱/梁/板模板（接触面积）",
            "m²",
            "{AREA}[模板接触面积]",
            "模板按接触面积 m² 结算，非构件体积（柱/梁混凝土另按 m³）",
            Specialty::Civil,
        ),
        rule(
            "DEFAULT-地面",
            "*地面*",
            "地面",
            "地面铺贴（地面面积）",
            "m²",
            "{AREA}[地面面积]",
            "地面按面积 m² 结算",
            Specialty::Decoration,
        ),
        rule(
            "DEFAULT-门窗",
            "*门窗*",
            "门窗",
            "门窗工程量（按规格樘）",
            "樘",
            "{COUNT}[樘数]",
            dw_note,
            Specialty::Civil,
        ),
        rule(
            "DEFAULT-DOOR",
            "*DOOR*",
            "门",
            "门工程量（按规格樘）",
            "樘",
            "{COUNT}[樘数]",
            dw_note,
            Specialty::Civil,
        ),
        rule(
            "DEFAULT-门",
            "*门*",
            "门",
            "门工程量（按规格樘）",
            "樘",
            "{COUNT}[樘数]",
            dw_note,
            Specialty::Civil,
        ),
        rule(
            "DEFAULT-WINDOW",
            "*WINDOW*",
            "窗",
            "窗工程量（按规格樘）",
            "樘",
            "{COUNT}[樘数]",
            dw_note,
            Specialty::Civil,
        ),
        rule(
            "DEFAULT-窗",
            "*窗*",
            "窗",
            "窗工程量（按规格樘）",
            "樘",
            "{COUNT}[樘数]",
            dw_note,
            Specialty::Civil,
        ),
        rule(
            "DEFAULT-WALL",
            "*WALL*",
            "墙",
            "砌体墙工程量",
            "m³",
            "{LEN}[墙长]*层高[层高]*墙厚[墙厚]",
            "墙按体积 m³ 结算；门窗洞口面积只作扣减（扣洞口行中减洞口面积量测），不得按墙面面积结算",
            Specialty::Civil,
        ),
        rule(
            "DEFAULT-墙",
            "*墙*",
            "墙",
            "砌体墙工程量",
            "m³",
            "{LEN}[墙长]*层高[层高]*墙厚[墙厚]",
            "墙按体积 m³ 结算；门窗洞口面积只作扣减（扣洞口行中减洞口面积量测），不得按墙面面积结算",
            Specialty::Civil,
        ),
        rule(
            "DEFAULT-COLUMN",
            "*COLUMN*",
            "柱",
            "柱混凝土工程量",
            "m³",
            "{AREA}[柱截面合计]*层高[柱高按层高]",
            "柱按体积 m³ 结算（截面积×柱高）；柱模板接触面积另按 m²",
            Specialty::Civil,
        ),
        rule(
            "DEFAULT-柱",
            "*柱*",
            "柱",
            "柱混凝土工程量",
            "m³",
            "{AREA}[柱截面合计]*层高[柱高按层高]",
            "柱按体积 m³ 结算（截面积×柱高）；柱模板接触面积另按 m²",
            Specialty::Civil,
        ),
        rule(
            "DEFAULT-BEAM",
            "*BEAM*",
            "梁",
            "梁混凝土工程量",
            "m³",
            "{LEN}[梁长]*梁宽[梁宽]*梁高[梁高]",
            "梁按体积 m³ 结算；梁宽/梁高为工程参数占位，请按截面改；梁模板接触面积另按 m²",
            Specialty::Civil,
        ),
        rule(
            "DEFAULT-梁",
            "*梁*",
            "梁",
            "梁混凝土工程量",
            "m³",
            "{LEN}[梁长]*梁宽[梁宽]*梁高[梁高]",
            "梁按体积 m³ 结算；梁宽/梁高为工程参数占位，请按截面改；梁模板接触面积另按 m²",
            Specialty::Civil,
        ),
    ]
}

/// 按类别（+图层名）取一条默认映射模板，供「存为映射」等入口使用，
/// 避免各处自拟单位（墙/梁误填 m²、门窗混加面积）。
/// 返回规则的 layer_pattern 已替换为传入图层（空则保留模板模式），
/// id 置空由调用方编号。类别推断不出返回 None。
pub fn default_mapping_for_category(category: &str, layer_pattern: &str) -> Option<MappingRule> {
    let text = format!("{category} {layer_pattern}");
    let want_category = if text.contains("抹灰") {
        "墙面抹灰"
    } else if text.contains("模板") {
        "模板"
    } else if text.contains("地面") {
        "地面"
    } else if text.contains("门窗") {
        "门窗"
    } else if text.contains('门') || text.to_ascii_uppercase().contains("DOOR") {
        "门"
    } else if text.contains('窗') || text.to_ascii_uppercase().contains("WINDOW") {
        "窗"
    } else if text.contains('墙') || text.to_ascii_uppercase().contains("WALL") {
        "墙"
    } else if text.contains('柱') || text.to_ascii_uppercase().contains("COLUMN") {
        "柱"
    } else if text.contains('梁') || text.to_ascii_uppercase().contains("BEAM") {
        "梁"
    } else {
        return None;
    };
    let mut rule = default_mappings()
        .into_iter()
        .find(|m| m.category == want_category)?;
    if !layer_pattern.trim().is_empty() {
        rule.layer_pattern = layer_pattern.trim().to_string();
    }
    rule.id = String::new();
    Some(rule)
}

/// 校验映射规则可否保存/应用：
/// - layer_pattern 与 block_pattern 至少填一个（否则匹配一切图纸元素）；
/// - category、item_name、unit 不能为空；
/// - 结算单位口径：墙/柱/梁必须 m³、门窗必须樘、抹灰/模板/地面/墙面
///   必须 m²（见 [`settlement_unit_for`]）；樘计量公式只能用 {COUNT}，
///   不得混加 {AREA}/{LEN}/{value}（洞口面积只作扣减量测）；
/// - formula_template 可为空（直接取主量测值，门窗除外须写 {COUNT}）；
///   非空时花括号须配平、占位符只能是 {LEN}/{AREA}/{COUNT}
///   （及旧 {value}/{id} 等别名），且占位以 1 代入后公式语法可解析。
pub fn validate_mapping(rule: &MappingRule) -> Result<(), String> {
    if rule.layer_pattern.trim().is_empty() && rule.block_pattern.trim().is_empty() {
        return Err("映射规则至少填写图层模式或图块模式之一".into());
    }
    if rule.category.trim().is_empty() {
        return Err("映射规则构件类别（category）不能为空".into());
    }
    if rule.item_name.trim().is_empty() {
        return Err("映射规则目标清单项（item_name）不能为空".into());
    }
    if rule.unit.trim().is_empty() {
        return Err("映射规则单位（unit）不能为空".into());
    }
    let expected_unit = settlement_unit_for(&rule.category, &rule.item_name);
    if let Some(expected) = expected_unit {
        if normalize_unit(&rule.unit) != expected {
            return Err(format!(
                "映射「{}」单位应为 {expected}（墙/柱/梁按 m³、门窗按樘、抹灰/模板/地面/墙面按 m²），当前为 {}",
                rule.item_name.trim(),
                rule.unit.trim()
            ));
        }
    }
    let placeholders = formula::extract_placeholders(rule.formula_template.trim());
    let kinds: Vec<Option<MappingPlaceholder>> = placeholders
        .iter()
        .map(|n| mapping_placeholder_kind(n))
        .collect();
    if normalize_unit(&rule.unit) == "樘" {
        if kinds.iter().any(|k| {
            matches!(
                k,
                Some(MappingPlaceholder::Area)
                    | Some(MappingPlaceholder::Len)
                    | Some(MappingPlaceholder::Value)
            )
        }) {
            return Err(
                "樘计量公式只能用 {COUNT}[樘数] 个数，不得混加 {AREA} 面积/{LEN} 长度/{value} 主量测值；洞口面积只作扣减量测"
                    .into(),
            );
        }
        if expected_unit == Some("樘") && !kinds.contains(&Some(MappingPlaceholder::Count)) {
            return Err(
                "门窗映射公式须用 {COUNT}[樘数] 按个数计量（按规格分组见门窗规格行），不得以面积/主量测值代替"
                    .into(),
            );
        }
    }
    let t = rule.formula_template.trim();
    if t.is_empty() {
        return Ok(());
    }
    let mut in_placeholder = false;
    for ch in t.chars() {
        match ch {
            '{' if in_placeholder => return Err("公式模板占位符花括号嵌套或未闭合".into()),
            '{' => in_placeholder = true,
            '}' if !in_placeholder => return Err("公式模板存在多余的 '}'".into()),
            '}' => in_placeholder = false,
            _ => {}
        }
    }
    if in_placeholder {
        return Err("公式模板占位符未闭合，缺少 '}'".into());
    }
    if t.contains("{}") {
        return Err("公式模板存在空占位符 {}".into());
    }
    for name in formula::extract_placeholders(t) {
        if mapping_placeholder_kind(&name).is_none() {
            return Err(format!(
                "公式模板含未知占位符 {{{name}}}，仅支持 {{LEN}}/{{AREA}}/{{COUNT}}"
            ));
        }
    }
    let probe = apply_mapping_formula(rule, 1.0, 1.0, 1.0);
    match formula::parse_formula(&probe) {
        Ok(Some(_)) => Ok(()),
        Ok(None) => Err("映射公式模板为空".into()),
        Err(e) => Err(format!("映射公式模板语法错误: {e}")),
    }
}

/// 简单 `*` 通配匹配（大小写不敏感）；空模式匹配一切。
pub fn wildcard_match(pattern: &str, text: &str) -> bool {
    let pat = pattern.trim();
    if pat.is_empty() {
        return true;
    }
    let pat_l = pat.to_ascii_lowercase();
    let text_l = text.trim().to_ascii_lowercase();
    let parts: Vec<&str> = pat_l.split('*').collect();
    if parts.len() == 1 {
        return pat_l == text_l;
    }
    let mut pos = 0usize;
    for (i, part) in parts.iter().enumerate() {
        if part.is_empty() {
            continue;
        }
        if i == 0 {
            if !text_l.starts_with(part) {
                return false;
            }
            pos = part.len();
        } else if i == parts.len() - 1 {
            return text_l[pos..].ends_with(part) && text_l.len() - part.len() >= pos;
        } else {
            match text_l[pos..].find(part) {
                Some(off) => pos += off + part.len(),
                None => return false,
            }
        }
    }
    true
}

/// 人工扣减类型（Hardy 评审 E2，防双扣数据层）：人工扣减必须
/// 标明扣的是什么，core 才能与本段已自动扣的同类量比对重合。
/// 旧 .gcsp 无此字段默认 [`ManualDeductionKind::Other`]（不臆测
/// 旧扣减的种类，UI 应提示补选类型/来源键）。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash, Default)]
pub enum ManualDeductionKind {
    /// 构造柱（与自动构造柱分摊扣减可能重合）
    TieColumn,
    /// 门窗洞口（与自动洞口扣减可能重合）
    DoorWindow,
    /// 其他（过梁、预留洞、签证等非自动扣减项；默认）
    #[default]
    Other,
}

impl ManualDeductionKind {
    pub fn label(&self) -> &'static str {
        match self {
            ManualDeductionKind::TieColumn => "构造柱",
            ManualDeductionKind::DoorWindow => "门窗",
            ManualDeductionKind::Other => "其他",
        }
    }

    pub fn all() -> [ManualDeductionKind; 3] {
        [
            ManualDeductionKind::TieColumn,
            ManualDeductionKind::DoorWindow,
            ManualDeductionKind::Other,
        ]
    }

    pub fn from_label(s: &str) -> Option<Self> {
        match s.trim() {
            "构造柱" => Some(ManualDeductionKind::TieColumn),
            "门窗" | "门窗洞口" | "洞口" => Some(ManualDeductionKind::DoorWindow),
            "其他" => Some(ManualDeductionKind::Other),
            _ => None,
        }
    }
}

/// 自动扣减种类（本段已自动扣明细，Hardy 评审 E2/E3）。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub enum AutoDeductionKind {
    /// 门窗洞口扣减体积
    Opening,
    /// 墙柱重叠扣减体积
    ColumnOverlap,
    /// 构造柱与砌体重叠扣减体积（组级总量按段长分摊）
    TieColumn,
}

impl AutoDeductionKind {
    pub fn label(&self) -> &'static str {
        match self {
            AutoDeductionKind::Opening => "门窗洞口",
            AutoDeductionKind::ColumnOverlap => "柱重叠",
            AutoDeductionKind::TieColumn => "构造柱",
        }
    }

    /// 与之同类的人工扣减类型（柱重叠无对应人工类型，只能靠
    /// 来源键判定重合）。
    pub fn manual_kind(&self) -> Option<ManualDeductionKind> {
        match self {
            AutoDeductionKind::Opening => Some(ManualDeductionKind::DoorWindow),
            AutoDeductionKind::ColumnOverlap => None,
            AutoDeductionKind::TieColumn => Some(ManualDeductionKind::TieColumn),
        }
    }
}

/// 本段一条已自动扣明细（Hardy 评审 E2）：供 UI 在人工扣减
/// 编辑处逐条列出「本段已自动扣 X」，用户填人工扣减前先看
/// 是否已扣过；随逐笔行落盘（`WallSegmentRecord.auto_deductions`），
/// 保存重开后仍可列出。`apportioned=true` 表示该量是组级总量
/// 按段长分摊到本段的估算量（E3，公式/备注统一标「分摊」），
/// 不是本段实测扣减。`source_key` 为本条的稳定来源键（如
/// `tie-column:group:240`、`opening:W001`），`source_keys` 为
/// 可识别的具体来源标识（如构造柱编号 `GZ1`、门窗编号
/// `C1515`）；人工扣减来源键与任一相等即判定确定双扣。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct AutoDeductionDetail {
    pub kind: AutoDeductionKind,
    /// 本段自动扣减体积（m³）
    #[serde(default)]
    pub amount_m3: f64,
    /// 是否组级分摊量（true=分摊估算，公式/备注标「分摊」）
    #[serde(default)]
    pub apportioned: bool,
    /// 稳定来源键（UI 列表选中回填人工扣减来源键用）
    #[serde(default)]
    pub source_key: String,
    /// 具体来源标识（构造柱编号/门窗编号等，可空）
    #[serde(default)]
    pub source_keys: Vec<String>,
}

impl Default for AutoDeductionKind {
    fn default() -> Self {
        AutoDeductionKind::Opening
    }
}

impl AutoDeductionDetail {
    pub fn new(
        kind: AutoDeductionKind,
        amount_m3: f64,
        apportioned: bool,
        source_key: impl Into<String>,
    ) -> Self {
        Self {
            kind,
            amount_m3,
            apportioned,
            source_key: source_key.into(),
            source_keys: Vec::new(),
        }
    }

    /// UI 列表一行文本：`构造柱 0.1234m³（分摊）` /
    /// `门窗洞口 0.4536m³（本段）`，分摊量统一带「分摊」字样。
    pub fn display_text(&self) -> String {
        format!(
            "{} {:.4}m³（{}）",
            self.kind.label(),
            self.amount_m3,
            if self.apportioned { "分摊" } else { "本段" }
        )
    }

    /// 人工扣减来源键是否与本条来源键/具体标识相等（确定双扣）。
    pub fn matches_source_key(&self, key: &str) -> bool {
        let key = normalize_deduction_source_key(key);
        if key.is_empty() {
            return false;
        }
        normalize_deduction_source_key(&self.source_key) == key
            || self
                .source_keys
                .iter()
                .any(|k| normalize_deduction_source_key(k) == key)
    }
}

/// 来源键归一：去空白、ASCII 大写（`gz1` 与 `GZ1` 同键）。
pub fn normalize_deduction_source_key(key: &str) -> String {
    key.trim().to_ascii_uppercase()
}

/// 人工扣减与自动扣减重合等级（Hardy 评审 E2 防双扣）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManualDeductionOverlap {
    /// 无重合迹象
    None,
    /// 可能重合：同类型自动扣减已存在，但来源键不足以确认
    /// 是同一处（须人工核对，不得静默双扣）
    Possible,
    /// 确定重合：人工扣减来源键与某条自动扣减来源键相等
    Definite,
}

/// 人工扣减重合判定结果：等级 + 命中的自动扣减明细 + 说明。
#[derive(Debug, Clone, PartialEq)]
pub struct ManualDeductionOverlapCheck {
    pub level: ManualDeductionOverlap,
    pub matched: Vec<AutoDeductionDetail>,
    pub message: String,
}

impl ManualDeductionOverlapCheck {
    pub fn is_overlap(&self) -> bool {
        self.level != ManualDeductionOverlap::None
    }
}

/// 人工扣减防双扣重合判定（Hardy 评审 E2）：
/// - 人工量 ≤0 或本段无自动扣减 → 无重合；
/// - 来源键与某条自动扣减来源键/具体标识相等 → 确定双扣；
/// - 类型为构造柱/门窗且本段已有同类自动扣减 → 可能双扣，
///   除非人工来源键已具体标识、且同类自动扣减的具体标识
///   列表非空且不含该键（可确认是另一处，如扣 GZ9 而自动
///   只扣了 GZ1）；
/// - 类型「其他」只靠来源键判定（过梁等本就不在自动扣减内）。
pub fn check_manual_deduction_overlap(
    kind: ManualDeductionKind,
    source_key: &str,
    amount_m3: f64,
    auto_details: &[AutoDeductionDetail],
) -> ManualDeductionOverlapCheck {
    let none = ManualDeductionOverlapCheck {
        level: ManualDeductionOverlap::None,
        matched: Vec::new(),
        message: String::new(),
    };
    if !amount_m3.is_finite() || amount_m3 <= 1e-9 {
        return none;
    }
    let active: Vec<&AutoDeductionDetail> = auto_details
        .iter()
        .filter(|d| d.amount_m3.is_finite() && d.amount_m3 > 1e-9)
        .collect();
    if active.is_empty() {
        return none;
    }
    let definite: Vec<AutoDeductionDetail> = active
        .iter()
        .filter(|d| d.matches_source_key(source_key))
        .map(|d| (*d).clone())
        .collect();
    if !definite.is_empty() {
        let list = definite
            .iter()
            .map(|d| d.display_text())
            .collect::<Vec<_>>()
            .join("、");
        return ManualDeductionOverlapCheck {
            level: ManualDeductionOverlap::Definite,
            matched: definite,
            message: format!(
                "人工扣减来源键「{}」与本段已自动扣明细重合（{list}），确定双扣，请删除人工扣减或改来源键后重算",
                source_key.trim()
            ),
        };
    }
    if kind == ManualDeductionKind::Other {
        return none;
    }
    let same_kind: Vec<&AutoDeductionDetail> = active
        .iter()
        .copied()
        .filter(|d| d.kind.manual_kind() == Some(kind))
        .collect();
    if same_kind.is_empty() {
        return none;
    }
    // 来源键已具体标识且同类自动扣减的具体标识可枚举、不含
    // 该键 → 可确认是另一处，不判重合。
    let key = normalize_deduction_source_key(source_key);
    if !key.is_empty()
        && same_kind.iter().all(|d| !d.source_keys.is_empty())
        && !same_kind.iter().any(|d| d.matches_source_key(source_key))
    {
        return none;
    }
    let matched: Vec<AutoDeductionDetail> = same_kind.iter().map(|d| (*d).clone()).collect();
    let list = matched
        .iter()
        .map(|d| d.display_text())
        .collect::<Vec<_>>()
        .join("、");
    ManualDeductionOverlapCheck {
        level: ManualDeductionOverlap::Possible,
        matched,
        message: format!(
            "人工扣减类型「{}」与本段已自动扣同类量重合（{list}），可能双扣，请核对是否同一处（填来源键可精确判定）",
            kind.label()
        ),
    }
}

/// 逐段洞口扣减完整性标记（Hardy 评审 E4）：逐笔行洞口扣减
/// 是逐段完整给出、组级分摊、还是缺失/对不上，必须明示，
/// 不得把「未给」静默当「本段无洞口」。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash, Default)]
pub enum OpeningDeductionCompleteness {
    /// 未声明且无组级洞口量可对账（旧数据/未接线）
    #[default]
    Unknown,
    /// 逐段完整给出（0 表示确认本段无洞口），或逐段和与组级
    /// 洞口面积×墙厚在舍入级内对账一致
    Complete,
    /// 明确未完整给出，或逐段和明显小于组级洞口量（有洞口
    /// 未落到段）
    Incomplete,
    /// 只有组级洞口面积，逐段量是按段长分摊的估算（标分摊）
    Apportioned,
    /// 逐段和与组级洞口量差异超过舍入级且逐段和更大
    /// （疑重复扣/规格口径不一致）
    Mismatch,
}

impl OpeningDeductionCompleteness {
    pub fn label(&self) -> &'static str {
        match self {
            OpeningDeductionCompleteness::Unknown => "洞口扣减完整性未声明",
            OpeningDeductionCompleteness::Complete => "洞口扣减逐段完整",
            OpeningDeductionCompleteness::Incomplete => "洞口扣减未完整",
            OpeningDeductionCompleteness::Apportioned => "洞口扣减组级分摊",
            OpeningDeductionCompleteness::Mismatch => "洞口扣减与组级量不一致",
        }
    }

    /// 是否须标待核对（完整以外均待核对）。
    pub fn needs_review(&self) -> bool {
        *self != OpeningDeductionCompleteness::Complete
    }
}

/// 逐笔行生成规则版本：生成逐笔行时写入
/// `WallSegmentRecord.rule_version`，规则口径变更时递增，
/// 审计时可区分旧行按哪一版规则生成。
pub const WALL_SEGMENT_RULE_VERSION: &str = "v1";

/// 逐笔墙段记录（v1.3.0-beta.1）：随逐笔计算行落盘（`CalcRow.seg`），
/// 保存重开后仍可按段端点精确定位到图纸对应墙段，并承载逐段人工
/// 状态（人工扣减/逐段高度/已确认/人工拆分来源），重新生成时 app
/// 按 (drawing_id, scope_tag, id) 回填 `AutoWallInput`，不靠解析
/// 行名/备注猜。全部字段 serde default，旧工程文件无此记录时
/// `CalcRow.seg` 为 None（未关联段几何，定位退回旧启发式）。
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct WallSegmentRecord {
    /// 段 ID（如 `W001`；人工拆分后为 `W001a`/`W001b`）
    #[serde(default)]
    pub id: String,
    /// 段端点 a（图纸原始坐标）；None=未关联段几何
    #[serde(default)]
    pub a: Option<(f64, f64)>,
    /// 段端点 b（图纸原始坐标）
    #[serde(default)]
    pub b: Option<(f64, f64)>,
    /// 来源图纸 id（与量测 drawing_id 同口径）
    #[serde(default)]
    pub drawing_id: String,
    /// 来源图幅标识（scope_tag；整图为空串，与自动算量标记同口径）
    #[serde(default)]
    pub scope_tag: String,
    /// 来源图幅名（展示用，可空）
    #[serde(default)]
    pub scope_name: String,
    /// 来源图层
    #[serde(default)]
    pub layer: String,
    /// 段中心线长 L（m，净长口径同墙网 length_m）
    #[serde(default)]
    pub length_m: f64,
    /// 墙厚 T（m，图示/识别墙厚）：回填校验以此与新识别段比对，
    /// 人工改厚不覆盖本字段（见 `manual_thickness_m`），否则
    /// 重新生成时校验会把人工改厚误判为段已变而拒绝回填。
    #[serde(default)]
    pub thickness_m: f64,
    /// 人工改墙厚（m，1.3.0 第3批）：Some=本段按此墙厚计量
    /// （段卡「改墙厚」/拾取墙段卡人工填厚），洞口扣减体积按
    /// 新旧厚比例换算，重新生成按段 ID 回填保留；None=用图示
    /// 厚 `thickness_m`。旧 .gcsp 无此字段默认 None。
    #[serde(default)]
    pub manual_thickness_m: Option<f64>,
    /// 逐段计算高度 H（m）：Some=人工逐段高度（公式[逐段墙高]，
    /// 不再扣梁高）；None=组净高口径（层高-梁高/层高）
    #[serde(default)]
    pub height_m: Option<f64>,
    /// 生成时组净高公式片段（如 `(5.5[层高]-0.6[梁高])`）：清除
    /// 逐段高度时 app 据此还原公式高度因子；旧数据为空
    #[serde(default)]
    pub default_height_expr: String,
    /// 段标记（桥接/延伸/修剪/T交点分段/碎段/洞口宽超段长/自由端等）
    #[serde(default)]
    pub flags: Vec<String>,
    /// 本段是否已人工确认（true=绿灯已核对，false=红灯待核对）
    #[serde(default)]
    pub confirmed: bool,
    /// 人工扣减体积（m³，与自动扣减分开记账，公式明示[人工扣减]）
    #[serde(default)]
    pub manual_deduction_m3: f64,
    /// 人工扣减说明（扣减 >0 时应填写理由）
    #[serde(default)]
    pub manual_deduction_note: String,
    /// 人工扣减类型（构造柱/门窗/其他，Hardy 评审 E2 防双扣）；
    /// 旧 .gcsp 无此字段默认「其他」，UI 应提示补选。
    #[serde(default)]
    pub manual_deduction_kind: ManualDeductionKind,
    /// 人工扣减来源键（如构造柱编号 `GZ1`、门窗编号 `C1515`，
    /// 或从本段自动扣明细列表选中的来源键）；与自动扣减来源
    /// 键相等即确定双扣。旧 .gcsp 默认空串。
    #[serde(default)]
    pub manual_deduction_source_key: String,
    /// 本段已自动扣明细（自动洞口/柱重叠/构造柱，含分摊标记
    /// 与来源键，Hardy 评审 E2/E3）：生成时由 core 写入，UI
    /// 在人工扣减编辑处逐条列出防双扣；旧 .gcsp 默认空。
    #[serde(default)]
    pub auto_deductions: Vec<AutoDeductionDetail>,
    /// 逐段洞口扣减完整性（Hardy 评审 E4）；旧 .gcsp 默认未声明。
    #[serde(default)]
    pub opening_deduction_completeness: OpeningDeductionCompleteness,
    /// 人工拆分来源段 ID（如 `W001a` 的 split_parent=`W001`）；
    /// 空=墙网原段。重新生成时 app 按此把原段展开为拆分叶段
    #[serde(default)]
    pub split_parent: String,
    /// 生成本段逐笔行所用的规则版本（如 `v1`，见
    /// [`WALL_SEGMENT_RULE_VERSION`]）；旧 .gcsp 无此字段默认空串
    /// （规则版本未知，不臆造）。
    #[serde(default)]
    pub rule_version: String,
    /// 生成时实际参数快照（如 `层高=5.5m 梁高=0.6m`，梁高仅在
    /// 实际扣梁高时出现）：参数事后改动时仍可审计本行生成口径。
    /// 旧 .gcsp 默认空串。
    #[serde(default)]
    pub param_snapshot: String,
    /// 本段记录最近更新时间（文本时间戳，由 app 在编辑人工
    /// 状态时打戳；core 生成时留空，core 无时钟依赖）。
    /// 旧 .gcsp 默认空串。
    #[serde(default)]
    pub updated_at: String,
    /// 本段人工核对确认时间（文本时间戳，由 app 在确认时
    /// 打戳；未确认/旧 .gcsp 默认空串）。
    #[serde(default)]
    pub verified_at: String,
    /// 本段材质标签（beta.5，如「砌体」「混凝土剪力墙」
    /// 「混凝土墙」「材质待核对」）：生成时由 core 按输入
    /// 材质写入，段卡直接显示，不再靠图层名现猜。旧 .gcsp
    /// 默认空串（材质未知，不臆造）。
    #[serde(default)]
    pub material_label: String,
    /// 本段材质判定依据（beta.5，cad `material_basis` 透传）：
    /// 段卡/审计显示。旧 .gcsp 默认空串。
    #[serde(default)]
    pub material_basis: String,
    /// 本段排除原因（beta.5）：非空表示默认应排除却被生成
    /// （已按待核对计），段卡明示。旧 .gcsp 默认空串。
    #[serde(default)]
    pub exclusion_reason: String,
}

impl WallSegmentRecord {
    /// 是否带可定位的段几何（端点齐全且有限）
    pub fn has_geometry(&self) -> bool {
        matches!((self.a, self.b), (Some(a), Some(b))
            if a.0.is_finite() && a.1.is_finite() && b.0.is_finite() && b.1.is_finite())
    }

    /// 本段自动扣减合计（m³，洞口+柱重叠+构造柱）。
    pub fn auto_deduction_total_m3(&self) -> f64 {
        self.auto_deductions
            .iter()
            .map(|d| d.amount_m3)
            .filter(|v| v.is_finite() && *v > 0.0)
            .sum()
    }

    /// 本段人工扣减与已自动扣明细的重合判定（E2 防双扣），
    /// UI 编辑人工扣减时即时调用提示，生成时 core 同样判定。
    pub fn manual_deduction_overlap_check(&self) -> ManualDeductionOverlapCheck {
        check_manual_deduction_overlap(
            self.manual_deduction_kind,
            &self.manual_deduction_source_key,
            self.manual_deduction_m3,
            &self.auto_deductions,
        )
    }

    /// 是否带须回填校验的人工状态（人工扣减/逐段高度/已确认/
    /// 拆分来源任一非默认）：重新生成回填前须过端点/长度校验
    /// （E5），无人工状态时回填无可套用、校验恒过。
    pub fn has_manual_state(&self) -> bool {
        self.manual_deduction_m3 > 1e-9
            || self.height_m.is_some()
            || self.manual_thickness_m.is_some()
            || self.confirmed
            || !self.split_parent.trim().is_empty()
    }

    /// 本段实际计量墙厚（m）：人工改厚优先，否则图示厚。
    pub fn effective_thickness_m(&self) -> f64 {
        self.manual_thickness_m
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(self.thickness_m)
    }
}

/// 逐笔行公式数值格式化（人工扣减/逐段高度字面量）：最多 6 位小数去尾零。
fn fmt_seg_num(v: f64) -> String {
    let s = format!("{v:.6}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() || s == "-0" {
        "0".to_string()
    } else {
        s.to_string()
    }
}

/// 逐笔墙段行公式：设置/清除人工扣减项（v1.3.0-beta.1）。
/// 先移除既有 `-X[人工扣减]`（防重复扣），`m3 > 0` 时在
/// `MAX(0,...)` 闭括号前（或公式末尾）明示 `-X[人工扣减]`，
/// 与自动扣减（洞口/柱重叠/构造柱）分开记账。`m3 <= 0` 只清除。
pub fn seg_formula_set_manual_deduction(formula: &str, m3: f64) -> String {
    let mut out = String::with_capacity(formula.len());
    let bytes = formula.as_bytes();
    let mut i = 0usize;
    while i < formula.len() {
        // 匹配 -<数字>[人工扣减]
        if bytes[i] == b'-' {
            let rest = &formula[i + 1..];
            let num_len = rest
                .find(|c: char| !(c.is_ascii_digit() || c == '.'))
                .unwrap_or(rest.len());
            if num_len > 0 && rest[num_len..].starts_with("[人工扣减]") {
                i += 1 + num_len + "[人工扣减]".len();
                continue;
            }
        }
        let ch_len = formula[i..]
            .chars()
            .next()
            .map(|c| c.len_utf8())
            .unwrap_or(1);
        out.push_str(&formula[i..i + ch_len]);
        i += ch_len;
    }
    if m3.is_finite() && m3 > 1e-9 {
        let term = format!("-{}[人工扣减]", fmt_seg_num(m3));
        if out.starts_with("MAX(0,") && out.ends_with(')') {
            out.insert_str(out.len() - 1, &term);
        } else {
            out.push_str(&term);
        }
    }
    out
}

/// 逐笔墙段行公式的高度因子区间（字节下标）：公式形如
/// `量测[墙段W001中心线长]*<高度因子>*<墙厚因子>[墙厚240]-扣减…`，
/// 高度因子可为 `2.5[逐段墙高]`、`(5.5[层高]-0.6[梁高])`、`层高[层高]`。
fn seg_formula_height_span(formula: &str) -> Option<(usize, usize)> {
    let thick_comment = formula.find("[墙厚")?;
    let sep2 = formula[..thick_comment].rfind('*')?;
    let first_close = formula.find("]*")?;
    let start = first_close + 2;
    if start >= sep2 {
        return None;
    }
    Some((start, sep2))
}

/// 取逐笔行公式当前高度因子文本（生成时捕获组净高口径存
/// `WallSegmentRecord.default_height_expr`，清除逐段高度时还原）。
pub fn seg_formula_height_expr(formula: &str) -> Option<String> {
    let (a, b) = seg_formula_height_span(formula)?;
    Some(formula[a..b].to_string())
}

/// 逐笔墙段行公式：把高度因子换成 `new_expr`（逐段高度
/// `2.5[逐段墙高]` 或还原的组净高因子）；公式不是逐笔墙段
/// 形态时原样返回。
pub fn seg_formula_set_height_expr(formula: &str, new_expr: &str) -> String {
    match seg_formula_height_span(formula) {
        Some((a, b)) => format!("{}{}{}", &formula[..a], new_expr, &formula[b..]),
        None => formula.to_string(),
    }
}

/// 逐笔墙段行公式：改墙厚（1.3.0 第3批）。把墙厚因子
/// `*<expr>[墙厚NNN]` 换成 `*<new>[墙厚NNN]`（人工改厚时
/// 注释带「·逐段改厚」），并把洞口扣减项
/// `-X[扣…门窗洞口体积…]` 按新旧厚比例换算（洞口体积=
/// 洞口面积×墙厚，面积不变、体积随厚缩放）；柱重叠/构造柱/
/// 人工扣减不随墙厚缩放（各有独立口径）。公式不是逐笔墙段
/// 形态（无 `[墙厚` 注释）或新旧厚无效时返回 None，调用方
/// 明示未应用，不得静默改一半。
pub fn seg_formula_set_thickness(
    formula: &str,
    old_thickness_m: f64,
    new_thickness_m: f64,
    manual: bool,
) -> Option<String> {
    if !old_thickness_m.is_finite()
        || old_thickness_m <= 0.0
        || !new_thickness_m.is_finite()
        || new_thickness_m <= 0.0
    {
        return None;
    }
    let thick_comment = formula.find("[墙厚")?;
    let comment_end = formula[thick_comment..].find(']')? + thick_comment;
    let sep = formula[..thick_comment].rfind('*')?;
    let ratio = new_thickness_m / old_thickness_m;
    let new_mm = (new_thickness_m * 1000.0).round() as i64;
    let comment = if manual {
        format!("[墙厚{new_mm}·逐段改厚]")
    } else {
        format!("[墙厚{new_mm}]")
    };
    let mut out = String::with_capacity(formula.len());
    out.push_str(&formula[..sep + 1]);
    out.push_str(&fmt_seg_num(new_thickness_m));
    out.push_str(&comment);
    // 墙厚因子之后的扣减项：洞口扣减按比例换算，其余原样
    let rest = &formula[comment_end + 1..];
    let bytes = rest.as_bytes();
    let mut i = 0usize;
    while i < rest.len() {
        if bytes[i] == b'-' {
            let after = &rest[i + 1..];
            let num_len = after
                .find(|c: char| !(c.is_ascii_digit() || c == '.'))
                .unwrap_or(after.len());
            if num_len > 0
                && after[num_len..].starts_with("[扣")
                && after[num_len..]
                    .split(']')
                    .next()
                    .is_some_and(|c| c.contains("门窗洞口体积"))
            {
                if let Ok(v) = after[..num_len].parse::<f64>() {
                    out.push('-');
                    out.push_str(&fmt_seg_num(v * ratio));
                    i += 1 + num_len;
                    continue;
                }
            }
        }
        let ch_len = rest[i..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
        out.push_str(&rest[i..i + ch_len]);
        i += ch_len;
    }
    Some(out)
}

/// 人工中点拆分时把公式中自动/人工扣减字面量减半（两半段各
/// 承担一半，总量不变）：只处理 `-X[扣…]` 与 `-X[人工扣减]`，
/// 高度因子内的 `-梁高[梁高]` 等不触碰。
pub fn seg_formula_halve_deductions(formula: &str) -> String {
    let mut out = String::with_capacity(formula.len());
    let mut rest = formula;
    loop {
        // 找下一个 -<数字>[扣 或 -<数字>[人工扣减]
        let mut found: Option<(usize, usize, f64)> = None;
        let bytes = rest.as_bytes();
        let mut i = 0usize;
        while i < rest.len() {
            if bytes[i] == b'-' {
                let after = &rest[i + 1..];
                let num_len = after
                    .find(|c: char| !(c.is_ascii_digit() || c == '.'))
                    .unwrap_or(after.len());
                if num_len > 0
                    && (after[num_len..].starts_with("[扣")
                        || after[num_len..].starts_with("[人工扣减]"))
                {
                    if let Ok(v) = after[..num_len].parse::<f64>() {
                        found = Some((i, i + 1 + num_len, v));
                        break;
                    }
                }
            }
            i += rest[i..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
        }
        match found {
            Some((a, b, v)) => {
                out.push_str(&rest[..a]);
                out.push('-');
                out.push_str(&fmt_seg_num(v / 2.0));
                rest = &rest[b..];
            }
            None => {
                out.push_str(rest);
                break;
            }
        }
    }
    out
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CalcRow {
    pub kind: RowKind,
    pub level: u8,
    pub collapsed: bool,
    pub specialty: Specialty,
    pub var_name: String,
    pub name: String,
    /// 部位（beta.7，如「一层」「A区」「客厅」）：计算书 11 列
    /// 第二列，拖拽填充可递增（见 [`crate::fill`]）；自动算量
    /// 生成行由分幅/楼层名带入。旧文件无此字段默认空
    #[serde(default)]
    pub location: String,
    pub formula: String,
    #[serde(default = "default_count")]
    pub count_expr: String,
    pub unit: String,
    pub note: String,
    #[serde(default)]
    pub source_measurement_id: Option<String>,
    #[serde(default)]
    pub source_label: Option<String>,
    #[serde(default)]
    pub manual_override: bool,
    /// 人工覆盖原因（审计表导出用，如「图纸标注与量测不符，按现场签证」）；
    /// 旧文件无此字段默认空串
    #[serde(default)]
    pub override_reason: String,
    /// 核对状态，旧文件默认待核对；旧文件 manual_override=true 时加载自动提升为手动覆盖
    #[serde(default)]
    pub review_status: ReviewStatus,
    /// 锁定后不应被编辑/重导静默覆盖，旧文件默认未锁定
    #[serde(default)]
    pub locked: bool,
    /// 不计入总量（beta.7）：true 时行量仍求值显示、公式仍可被
    /// 引用，但不进分组小计/分类汇总/清单/导出总量（见
    /// [`counts_toward_total`]）；取消勾选即恢复计入。旧文件默认
    /// false（计入，与旧口径一致）
    #[serde(default)]
    pub exclude_from_total: bool,
    /// 楼层（如 "一层" / "B1"），汇总按楼层聚合用；空时回退来源图纸楼层。旧文件默认空
    #[serde(default)]
    pub floor: String,
    /// 清单项目编码（如 "010401001001"），清单导出用；旧文件默认空
    #[serde(default)]
    pub item_code: String,
    /// 清单项目特征（如 "240厚页岩砖，M5砂浆"），清单导出用；空时回退备注。旧文件默认空
    #[serde(default)]
    pub item_feature: String,
    /// 用户自定义编号（beta.32 编号可编辑）：非空（trim 后）时
    /// [`evaluate_tree`] 的 `tree_code` 优先用它，清空恢复自动编号；
    /// 不影响自动编号计数。旧文件无此字段默认空
    #[serde(default)]
    pub custom_code: String,
    /// 逐笔墙段记录（v1.3.0-beta.1，见 [`WallSegmentRecord`]）：
    /// 逐笔墙段行生成时由 app 回填段几何/人工状态并随工程落盘；
    /// 非逐笔行与旧文件为 None。
    #[serde(default)]
    pub seg: Option<WallSegmentRecord>,
    /// 所属计算表 id（beta.8 多计算表，见 [`crate::sheets`]）：
    /// 空 = 未归属（旧文件行/构造器新行），`ensure_sheets` 时归
    /// 当前表；未知 id 归第一张表。旧文件无此字段默认空。
    #[serde(default)]
    pub sheet_id: String,
}

/// 汇总子行标记（beta.31 C1）：逐间明细子行备注带此标记。
///
/// 子行只作汇总行公式引用与导出附表（计算书/审计表）逐间追溯，
/// **不参与**分组小计（[`evaluate_tree`] 的 `group_totals`）、分类
/// 汇总与清单聚合（[`crate::summarize`]）及导出分类汇总——同组
/// 末尾的汇总行才是结算行，避免子行与汇总行双计。沿用本应用
/// 备注标记机制（同 `[自动算量]`），不新增行字段，旧工程文件与
/// 界面编辑（保留备注）均兼容；删掉备注中的标记即恢复普通明细行
/// 参与聚合（同时会与汇总行双计，生成行备注已明示）。注意汇总行
/// 自身备注不得含此标记字面量，否则会被误判为子行排除聚合。
pub const SUMMARY_DETAIL_MARK: &str = "[汇总子行]";

/// 一行是否汇总子行（逐间明细，见 [`SUMMARY_DETAIL_MARK`]）。
pub fn is_summary_detail_row(row: &CalcRow) -> bool {
    row.kind == RowKind::Item && row.note.contains(SUMMARY_DETAIL_MARK)
}

/// 一行是否计入总量（beta.7 单一口径）：明细行、未勾「不计入
/// 总量」、且非汇总子行。分组小计（[`evaluate_tree`]）、分类
/// 汇总（[`crate::summarize`]）、清单与导出总量（gcsp-export）
/// 全部以此判定，禁止各处自创条件。不计行本身仍求值显示、
/// 变量仍可被下方公式引用（引用行计入与否看引用行自身标志）。
pub fn counts_toward_total(row: &CalcRow) -> bool {
    row.kind == RowKind::Item && !row.exclude_from_total && !is_summary_detail_row(row)
}

impl Default for CalcRow {
    fn default() -> Self {
        Self {
            kind: RowKind::Item,
            level: 0,
            collapsed: false,
            specialty: Specialty::Civil,
            var_name: String::new(),
            name: String::new(),
            location: String::new(),
            formula: String::new(),
            count_expr: default_count(),
            unit: String::new(),
            note: String::new(),
            source_measurement_id: None,
            source_label: None,
            manual_override: false,
            override_reason: String::new(),
            review_status: ReviewStatus::Pending,
            locked: false,
            exclude_from_total: false,
            floor: String::new(),
            item_code: String::new(),
            item_feature: String::new(),
            custom_code: String::new(),
            seg: None,
            sheet_id: String::new(),
        }
    }
}

fn default_count() -> String {
    "1".into()
}
fn default_schema_ver() -> u32 {
    2
}

impl CalcRow {
    pub fn group(level: u8, specialty: Specialty, name: impl Into<String>) -> Self {
        Self {
            kind: RowKind::Group,
            level: level.min(3),
            collapsed: false,
            specialty,
            var_name: String::new(),
            name: name.into(),
            location: String::new(),
            formula: String::new(),
            count_expr: String::new(),
            unit: String::new(),
            note: String::new(),
            source_measurement_id: None,
            source_label: None,
            manual_override: false,
            override_reason: String::new(),
            review_status: ReviewStatus::Pending,
            locked: false,
            exclude_from_total: false,
            floor: String::new(),
            item_code: String::new(),
            item_feature: String::new(),
            custom_code: String::new(),
            seg: None,
            sheet_id: String::new(),
        }
    }

    pub fn item(
        level: u8,
        specialty: Specialty,
        var_name: impl Into<String>,
        name: impl Into<String>,
        formula: impl Into<String>,
        count_expr: impl Into<String>,
        unit: impl Into<String>,
        note: impl Into<String>,
    ) -> Self {
        Self {
            kind: RowKind::Item,
            level: level.min(3),
            collapsed: false,
            specialty,
            var_name: var_name.into(),
            name: name.into(),
            location: String::new(),
            formula: formula.into(),
            count_expr: count_expr.into(),
            unit: unit.into(),
            note: note.into(),
            source_measurement_id: None,
            source_label: None,
            manual_override: false,
            override_reason: String::new(),
            review_status: ReviewStatus::Pending,
            locked: false,
            exclude_from_total: false,
            floor: String::new(),
            item_code: String::new(),
            item_feature: String::new(),
            custom_code: String::new(),
            seg: None,
            sheet_id: String::new(),
        }
    }

    pub fn item_from_measurement(
        level: u8,
        specialty: Specialty,
        name: impl Into<String>,
        formula: impl Into<String>,
        unit: impl Into<String>,
        note: impl Into<String>,
        meas: &MeasurementRecord,
    ) -> Self {
        Self {
            kind: RowKind::Item,
            level: level.min(3),
            collapsed: false,
            specialty,
            var_name: String::new(),
            name: name.into(),
            location: String::new(),
            formula: formula.into(),
            count_expr: "1".into(),
            unit: unit.into(),
            note: note.into(),
            source_measurement_id: Some(meas.id.clone()),
            source_label: Some(meas.label.clone()),
            manual_override: false,
            override_reason: String::new(),
            review_status: ReviewStatus::Pending,
            locked: false,
            exclude_from_total: false,
            floor: String::new(),
            item_code: String::new(),
            item_feature: String::new(),
            custom_code: String::new(),
            seg: None,
            sheet_id: String::new(),
        }
    }
}

impl CalcRow {
    /// 链式设置清单项目特征（规格/结算口径区分，如「墙按体积 m³ 结算」）。
    pub fn with_item_feature(mut self, feature: impl Into<String>) -> Self {
        self.item_feature = feature.into();
        self
    }

    /// 展示用状态：求值出错优先显示「错误」，人工覆盖其次，其余用存储字段。
    pub fn effective_review_status(&self, has_error: bool) -> ReviewStatus {
        if has_error {
            ReviewStatus::Error
        } else if self.manual_override {
            ReviewStatus::ManualOverride
        } else {
            self.review_status
        }
    }

    /// 标记人工覆盖并记录原因（原因为空时保留原有原因，不清空审计信息）。
    pub fn mark_manual_override(&mut self, reason: impl Into<String>) {
        self.manual_override = true;
        self.review_status = ReviewStatus::ManualOverride;
        let reason = reason.into();
        if !reason.trim().is_empty() {
            self.override_reason = reason;
        }
    }

    pub fn is_editable(&self) -> bool {
        !self.locked
    }

    /// 重导/批量更新时是否必须人工确认（手动覆盖或已锁定，不得静默覆盖）。
    pub fn requires_manual_confirm(&self) -> bool {
        self.manual_override || self.locked || self.review_status == ReviewStatus::ManualOverride
    }
}

pub fn builtin_constants() -> Vec<(&'static str, f64, &'static str)> {
    vec![
        ("Φ6", 0.222, "kg/m"),
        ("Φ8", 0.395, "kg/m"),
        ("Φ10", 0.617, "kg/m"),
        ("Φ12", 0.888, "kg/m"),
        ("Φ14", 1.208, "kg/m"),
        ("Φ16", 1.578, "kg/m"),
        ("Φ18", 1.998, "kg/m"),
        ("Φ20", 2.466, "kg/m"),
        ("Φ22", 2.984, "kg/m"),
        ("Φ25", 3.853, "kg/m"),
    ]
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProjectDoc {
    #[serde(default = "default_schema_ver")]
    pub schema_version: u32,
    pub project_name: String,
    pub expr_decimals: u8,
    pub total_decimals: u8,
    pub rows: Vec<CalcRow>,
    #[serde(default)]
    pub drawings: Vec<SavedCadDrawing>,
    #[serde(default)]
    pub measurements: Vec<MeasurementRecord>,
    /// 图层/图块→构件→清单项映射模板，旧文件默认空
    #[serde(default)]
    pub mappings: Vec<MappingRule>,
    /// 用户自定义公式模板，旧文件默认空
    #[serde(default)]
    pub custom_templates: Vec<CustomTemplate>,
    /// 工程级参数表（层高/墙厚/保温系数…），公式可直接引用参数名；
    /// 旧文件无此字段时默认空表（serde 兼容），见 params 模块
    #[serde(default)]
    pub parameters: Vec<ProjectParameter>,
    /// 图纸重导差异记录（审计追溯，apply_measurement_diff 自动追加）；
    /// 旧文件无此字段时默认空表，见 diff 模块
    #[serde(default)]
    pub diff_records: Vec<DiffRecord>,
    /// 图层/图块指认（评审步骤4：墙/柱/门窗/家具/忽略，用户一次确认后
    /// 识别只在指认图层配对）；kind 为中文类别名，旧文件默认空
    #[serde(default)]
    pub layer_assignments: Vec<LayerAssignmentRecord>,
    /// 计算表清单（beta.8 多计算表，见 [`crate::sheets`]）；
    /// 旧文件无此字段默认空，加载时 `ensure_sheets` 建「计算表1」
    #[serde(default)]
    pub sheets: Vec<CalcSheet>,
    /// 计算表文件夹清单（beta.8）；旧文件默认空
    #[serde(default)]
    pub folders: Vec<CalcFolder>,
    /// 当前计算表 id（beta.8）；空/未知时当前表为第一张表，
    /// `ensure_sheets` 写回规范值。旧文件默认空
    #[serde(default)]
    pub active_sheet_id: String,
}

/// 一条图层/图块指认记录（随工程保存，跨图纸复用同名图层指认）。
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct LayerAssignmentRecord {
    pub name: String,
    #[serde(default)]
    pub is_block: bool,
    /// 墙/柱/门窗/梁/家具/忽略/其他
    pub kind: String,
    #[serde(default)]
    pub confirmed: bool,
}

impl ProjectDoc {
    pub fn from_json_str(txt: &str) -> Result<Self, String> {
        let mut doc = serde_json::from_str::<ProjectDoc>(txt)
            .map_err(|e| format!("无法识别的工程文件格式: {e}"))?;
        if doc.schema_version < 2 {
            doc.schema_version = 2;
        }
        // 旧文件兼容：自定义模板 fields 无 name，以 label 充当参数名
        for tpl in &mut doc.custom_templates {
            for p in &mut tpl.params {
                if p.name.trim().is_empty() {
                    p.name = p.label.trim().to_string();
                }
            }
        }
        // 旧文件兼容：只有 manual_override 布尔、没有 review_status 时提升状态
        for row in &mut doc.rows {
            if row.manual_override && row.review_status == ReviewStatus::Pending {
                row.review_status = ReviewStatus::ManualOverride;
            }
        }
        // beta.8 多计算表：旧文件建「计算表1」全行归入（量不变），
        // 空 sheet_id 行归当前表、未知 id 归第一表（见 sheets 模块）
        doc.ensure_sheets();
        Ok(doc)
    }

    /// 按图层/图块找第一条匹配的映射模板。
    pub fn find_mapping(&self, layer: &str, block_name: Option<&str>) -> Option<&MappingRule> {
        self.mappings.iter().find(|m| m.matches(layer, block_name))
    }

    /// 按名取工程参数值（公式变量），无此参数返回 None。
    pub fn parameter_value(&self, name: &str) -> Option<f64> {
        self.parameters
            .iter()
            .find(|p| p.name.trim() == name.trim())
            .map(|p| p.value)
    }

    /// 设置已有参数的值；参数不存在或值非有限时报错（不自动新建，避免拼写错误静默建参）。
    pub fn set_parameter(&mut self, name: &str, value: f64) -> Result<(), String> {
        if !value.is_finite() {
            return Err(format!("参数「{name}」的值必须为有限数"));
        }
        match self
            .parameters
            .iter_mut()
            .find(|p| p.name.trim() == name.trim())
        {
            Some(p) => {
                p.value = value;
                Ok(())
            }
            None => Err(format!("工程参数「{name}」不存在")),
        }
    }

    /// 新增或更新一条参数（按名匹配）；校验名称合法性与值有限性。
    pub fn upsert_parameter(&mut self, param: ProjectParameter) -> Result<(), String> {
        param.validate()?;
        let name = param.name.trim().to_string();
        match self.parameters.iter_mut().find(|p| p.name.trim() == name) {
            Some(existing) => *existing = param,
            None => self.parameters.push(param),
        }
        Ok(())
    }

    /// 删除参数，返回是否删到。
    pub fn remove_parameter(&mut self, name: &str) -> bool {
        let before = self.parameters.len();
        self.parameters.retain(|p| p.name.trim() != name.trim());
        self.parameters.len() != before
    }

    /// 参数表为空时填入默认参数（层高/墙厚/保温系数…），返回是否填充。
    /// 旧工程打开后由界面决定是否调用，加载本身不自动改数据。
    pub fn ensure_default_parameters(&mut self) -> bool {
        if self.parameters.is_empty() {
            self.parameters = default_parameters();
            true
        } else {
            false
        }
    }

    /// 映射表为空时填入默认映射（墙/柱/梁 m³、门窗 {COUNT} 樘、
    /// 抹灰/模板/地面 m²），返回是否填充。旧工程打开后由界面决定是否调用。
    pub fn ensure_default_mappings(&mut self) -> bool {
        if self.mappings.is_empty() {
            self.mappings = default_mappings();
            true
        } else {
            false
        }
    }

    /// 校验参数表（重名/非法名/非有限值），返回全部问题。
    pub fn validate_parameters(&self) -> Vec<String> {
        validate_parameters(&self.parameters)
    }
}

impl Default for ProjectDoc {
    fn default() -> Self {
        Self {
            schema_version: 2,
            project_name: "示例住宅楼工程计算书".into(),
            expr_decimals: 4,
            total_decimals: 3,
            drawings: Vec::new(),
            measurements: Vec::new(),
            mappings: default_mappings(),
            custom_templates: Vec::new(),
            parameters: default_parameters(),
            diff_records: Vec::new(),
            layer_assignments: Vec::new(),
            sheets: vec![CalcSheet {
                id: DEFAULT_SHEET_ID.to_string(),
                name: "计算表1".to_string(),
                folder_id: String::new(),
            }],
            folders: Vec::new(),
            active_sheet_id: DEFAULT_SHEET_ID.to_string(),
            rows: vec![
                CalcRow::group(0, Specialty::Civil, "土建工程"),
                CalcRow::group(1, Specialty::Civil, "基础与砌体工程"),
                CalcRow::item(
                    2,
                    Specialty::Civil,
                    "V独基",
                    "独立基础混凝土",
                    "(2.4*2.4*0.3[下阶] + PRISMOID(2.4,2.4,0.8,0.8,0.25)[棱台]) * 6[6个基础]",
                    "1",
                    "m³",
                    "C30商砼，6个相同独基",
                ),
                CalcRow::item(
                    2,
                    Specialty::Civil,
                    "V外墙",
                    "一层外墙砌筑",
                    "((12.6+8.4)*2*3.0[毛墙] - 1.5*2.1[门] - 1.8*1.5*4[窗]) * 0.24[240墙厚]",
                    "1",
                    "m³",
                    "240砖墙，扣除门窗洞口面积；墙按体积 m³ 结算，门窗本身按规格以樘计量",
                )
                .with_item_feature("240厚砖墙，墙按体积 m³ 结算，扣门窗洞口面积"),
                CalcRow::group(0, Specialty::Mep, "水电安装工程"),
                CalcRow::item(
                    1,
                    Specialty::Mep,
                    "V保温",
                    "给水管橡塑保温",
                    "PIPE_INSU(0.108[外径],0.03[厚],45.5[水平]+3.6*2[立管])",
                    "1",
                    "m³",
                    "按1.033绝热规范系数",
                ),
                CalcRow::item(
                    1,
                    Specialty::Mep,
                    "L照明",
                    "照明穿线 BV-2.5",
                    "(36.4[平面] + (3.2-1.3)*5[开关立管] + 0.5*2[预留]) * 3[3根线]",
                    "1",
                    "m",
                    "平面+竖向立管+配电箱预留",
                ),
                CalcRow::group(0, Specialty::Decoration, "室内装修工程"),
                CalcRow::item(
                    1,
                    Specialty::Decoration,
                    "S客厅",
                    "客厅地面面积",
                    "5.4*4.2[主客厅] + 1.2*2.4[过道]",
                    "1",
                    "m²",
                    "地面按面积 m² 结算，供下方找平层引用",
                )
                .with_item_feature("地面按面积 m² 结算"),
                CalcRow::item(
                    1,
                    Specialty::Decoration,
                    "V找平",
                    "客厅砂浆找平层",
                    "S客厅 * 0.03[30mm厚] * 1.02[2%损耗]",
                    "1",
                    "m³",
                    "自动联动 S客厅",
                ),
                CalcRow::group(0, Specialty::Rebar, "钢筋工程"),
                CalcRow::item(
                    1,
                    Specialty::Rebar,
                    "G纵筋",
                    "KL1 上部通长筋",
                    "(6.0[净跨] + 1.4[两端锚固]) * Φ20 * 4[4根]",
                    "1",
                    "kg",
                    "HRB400 Φ20，理论重2.466",
                ),
            ],
        }
    }
}

#[derive(Debug, Clone)]
pub struct EvalRowOutput {
    pub visible: bool,
    pub tree_code: String,
    pub seq_label: String,
    pub expr_value: Result<f64, String>,
    pub count_value: Result<f64, String>,
    pub subtotal: Result<f64, String>,
    pub group_totals: BTreeMap<String, f64>,
    pub single_unit_sum: Option<(f64, String)>,
}

pub fn round_n(v: f64, decimals: u8) -> f64 {
    let f = 10f64.powi(decimals as i32);
    let r = (v * f).round() / f;
    if r == -0.0 { 0.0 } else { r }
}

/// 计算书筛选可见行（beta.4 筛选卡顿优化）：只过滤已算好的
/// evals，不重算公式/汇总；单遍正扫明细匹配 + 逆扫分组
/// （旧版每组向前扫子树 O(n²)）。status=None 表示全部。
/// query 已小写化（空=不搜）。focus 为分部聚焦行区间。
pub fn filter_visible_rows(
    rows: &[CalcRow],
    evals: &[EvalRowOutput],
    status: Option<ReviewStatus>,
    query: &str,
    focus: Option<std::ops::Range<usize>>,
) -> Vec<usize> {
    let n = rows.len().min(evals.len());
    let filtering = !query.is_empty() || status.is_some();
    let mut item_match = vec![false; n];
    for i in 0..n {
        let row = &rows[i];
        if row.kind != RowKind::Item {
            continue;
        }
        if let Some(st) = status {
            if row.effective_review_status(evals[i].subtotal.is_err()) != st {
                continue;
            }
        }
        if query.is_empty() {
            item_match[i] = true;
            continue;
        }
        let hay = format!(
            "{} {} {} {} {} {} {}",
            row.location,
            row.name,
            row.formula,
            row.var_name,
            row.source_label.as_deref().unwrap_or(""),
            row.source_measurement_id.as_deref().unwrap_or(""),
            row.note
        )
        .to_lowercase();
        item_match[i] = hay.contains(query);
    }
    // 逆扫：stack 存 (level, 子树有匹配)
    let mut group_match = vec![false; n];
    let mut stack: Vec<(u8, bool)> = Vec::new();
    for i in (0..n).rev() {
        let row = &rows[i];
        if row.kind == RowKind::Group {
            let mut has = !query.is_empty() && row.name.to_lowercase().contains(query);
            while let Some(&(lvl, m)) = stack.last() {
                if lvl <= row.level {
                    break;
                }
                has |= m;
                stack.pop();
            }
            group_match[i] = has;
            stack.push((row.level, has));
        } else {
            stack.push((row.level, item_match[i]));
        }
    }
    (0..n)
        .filter(|&i| {
            if !evals[i].visible && !filtering {
                return false;
            }
            if filtering {
                let show = if rows[i].kind == RowKind::Group {
                    group_match[i]
                } else {
                    item_match[i]
                };
                if !show {
                    return false;
                }
            }
            if let Some(rng) = &focus {
                if !rng.contains(&i) {
                    return false;
                }
            }
            true
        })
        .collect()
}

/// 求值全部计算行，outputs 与 rows 同序同长。
///
/// beta.8 多计算表：编号（level_counters）/R 标签 seq/折叠
/// collapsed/变量表均按表独立（行按 effective sheet_id 分组，
/// 交错存放亦然；未 ensure 的 doc 口径见 [`crate::sheets`]）。
/// 内置常量/工程参数/图纸量测注入每张表的变量表；行变量只在
/// 本表内引用——引用他表 var_name 明确报错「跨计算表引用 …，
/// 一期不支持」；同表下方定义仍报错。分组小计只汇总同表后续行
/// （遇同表 level<= 分组行终止，他表行跳过不终止）。旧文件全
/// 默认表，编号/量与 beta.7 一致。
pub fn evaluate_tree(doc: &ProjectDoc) -> Vec<EvalRowOutput> {
    let n = doc.rows.len();
    let sheet_ids = doc.effective_sheet_ids();

    // 每表基础变量：内置常量 < 工程参数 < 图纸量测（后注入者覆盖），
    // 计算行变量求值后写入本表变量表（最高优先级）
    let mut base_vars: HashMap<String, f64> = HashMap::new();
    for (k, v, _) in builtin_constants() {
        base_vars.insert(k.to_string(), v);
    }
    for (k, v) in parameter_vars(&doc.parameters) {
        base_vars.insert(k, v);
    }
    for m in &doc.measurements {
        base_vars.insert(m.id.clone(), m.raw_value);
    }

    /// 单表求值状态（按表独立）
    struct SheetState {
        vars: HashMap<String, f64>,
        seq: usize,
        level_counters: [usize; 4],
        collapsed_at: Option<u8>,
    }
    let mut states: HashMap<String, SheetState> = HashMap::new();

    // 变量定义行：(表 id, var_name) -> 行下标（同表重复时后者覆盖，
    // 与单表旧口径一致）；另记 var_name 在他表的首个定义表，
    // 供跨表引用报错点名
    let mut var_owner_row: HashMap<(String, String), usize> = HashMap::new();
    let mut var_other_sheet: HashMap<String, Vec<String>> = HashMap::new();
    for (idx, row) in doc.rows.iter().enumerate() {
        if row.kind == RowKind::Item {
            let vn = row.var_name.trim();
            if !vn.is_empty() {
                var_owner_row.insert((sheet_ids[idx].clone(), vn.to_string()), idx);
                let sheets_of_var = var_other_sheet.entry(vn.to_string()).or_default();
                if !sheets_of_var.contains(&sheet_ids[idx]) {
                    sheets_of_var.push(sheet_ids[idx].clone());
                }
            }
        }
    }

    // 公式/系数引用检查：自引用、同表下方定义、跨表引用。
    // 基础变量（内置/参数/量测）每表可用，不判跨表
    let check_refs =
        |refs: &[String], idx: usize, row: &CalcRow, row_tag: &str| -> Option<String> {
            let mut seen = HashSet::new();
            for r in refs {
                if !seen.insert(r.clone()) {
                    continue;
                }
                if r.eq_ignore_ascii_case(row_tag)
                    || (!row.var_name.trim().is_empty() && r == row.var_name.trim())
                {
                    return Some(format!("自引用 '{r}'"));
                }
                if let Some(&owner_idx) = var_owner_row.get(&(sheet_ids[idx].clone(), r.clone())) {
                    if owner_idx > idx {
                        return Some(format!("变量 '{r}' 定义在下方第 {} 行", owner_idx + 1));
                    }
                    continue;
                }
                if !base_vars.contains_key(r) && !r.eq_ignore_ascii_case("PI") {
                    if let Some(owner_sheet) = var_other_sheet
                        .get(r)
                        .and_then(|ss| ss.iter().find(|sid| *sid != &sheet_ids[idx]))
                    {
                        let name = doc.sheet_name(owner_sheet);
                        let name = if name.is_empty() {
                            owner_sheet.as_str()
                        } else {
                            name
                        };
                        return Some(format!(
                            "跨计算表引用 '{r}'（在「{name}」），一期不支持，请在本表内引用"
                        ));
                    }
                }
            }
            None
        };

    let mut outputs = Vec::with_capacity(n);
    for (idx, row) in doc.rows.iter().enumerate() {
        let state = states
            .entry(sheet_ids[idx].clone())
            .or_insert_with(|| SheetState {
                vars: base_vars.clone(),
                seq: 0,
                level_counters: [0; 4],
                collapsed_at: None,
            });

        let visible = if let Some(cl) = state.collapsed_at {
            if row.level > cl {
                false
            } else {
                state.collapsed_at = None;
                true
            }
        } else {
            true
        };
        if visible && row.kind == RowKind::Group && row.collapsed {
            state.collapsed_at = Some(row.level);
        }

        let lvl = (row.level as usize).min(3);
        state.level_counters[lvl] += 1;
        for c in &mut state.level_counters[(lvl + 1)..] {
            *c = 0;
        }
        let auto_code = state.level_counters[..=lvl]
            .iter()
            .map(|c| c.max(&1).to_string())
            .collect::<Vec<_>>()
            .join(".");
        // 编号可编辑（beta.32）：自定义编号非空（trim 后）优先，
        // 清空（或只剩空白）恢复自动编号；计数器照常推进，
        // 故自定义行不改变其它行的自动编号，清空后原号恢复
        let custom_code = row.custom_code.trim();
        let code = if custom_code.is_empty() {
            auto_code
        } else {
            custom_code.to_string()
        };

        if row.kind == RowKind::Group {
            outputs.push(EvalRowOutput {
                visible,
                tree_code: code,
                seq_label: String::new(),
                expr_value: Ok(0.0),
                count_value: Ok(0.0),
                subtotal: Ok(0.0),
                group_totals: BTreeMap::new(),
                single_unit_sum: None,
            });
            continue;
        }

        state.seq += 1;
        let row_tag = format!("R{}", state.seq);

        let expr_res = match formula::parse_formula(&row.formula) {
            Ok(Some(ast)) => {
                let mut refs = Vec::new();
                formula::collect_vars(&ast, &mut refs);
                match check_refs(&refs, idx, row, &row_tag) {
                    Some(err) => Err(err),
                    None => {
                        formula::eval_expr(&ast, &state.vars).map(|v| round_n(v, doc.expr_decimals))
                    }
                }
            }
            Ok(None) => Ok(0.0),
            Err(e) => Err(e),
        };

        let count_res = if row.count_expr.trim().is_empty() {
            Ok(1.0)
        } else {
            match formula::parse_formula(&row.count_expr) {
                Ok(Some(ast)) => {
                    let mut refs = Vec::new();
                    formula::collect_vars(&ast, &mut refs);
                    match check_refs(&refs, idx, row, &row_tag) {
                        Some(err) => Err(err),
                        None => formula::eval_expr(&ast, &state.vars),
                    }
                }
                Ok(None) => Ok(1.0),
                Err(e) => Err(e),
            }
        };

        let subtotal = match (&expr_res, &count_res) {
            (Ok(ev), Ok(cv)) => Ok(round_n(ev * cv, doc.total_decimals)),
            (Err(e), _) => Err(e.clone()),
            (_, Err(e)) => Err(format!("系数错误: {e}")),
        };

        if let Ok(sub_val) = subtotal {
            state.vars.insert(row_tag.clone(), sub_val);
            let vn = row.var_name.trim();
            if !vn.is_empty() {
                state.vars.insert(vn.to_string(), sub_val);
            }
        }

        outputs.push(EvalRowOutput {
            visible,
            tree_code: code,
            seq_label: row_tag,
            expr_value: expr_res,
            count_value: count_res,
            subtotal,
            group_totals: BTreeMap::new(),
            single_unit_sum: None,
        });
    }

    for g_idx in 0..n {
        if doc.rows[g_idx].kind != RowKind::Group {
            continue;
        }
        let g_lvl = doc.rows[g_idx].level;
        let mut sums: BTreeMap<String, f64> = BTreeMap::new();
        for j in (g_idx + 1)..n {
            if sheet_ids[j] != sheet_ids[g_idx] {
                continue; // 他表行跳过，不终止本表分组范围
            }
            if doc.rows[j].level <= g_lvl {
                break;
            }
            // 汇总子行不进分组小计（同组汇总行已含子行之和，
            // 两者同计即双计，beta.31 C1）；勾「不计入总量」的行
            // 同样不进小计（beta.7，行量保留显示）。统一口径见
            // counts_toward_total
            if counts_toward_total(&doc.rows[j]) {
                if let Ok(val) = outputs[j].subtotal {
                    let u = if doc.rows[j].unit.trim().is_empty() {
                        "无单位".to_string()
                    } else {
                        doc.rows[j].unit.trim().to_string()
                    };
                    *sums.entry(u).or_insert(0.0) += val;
                }
            }
        }
        if sums.len() == 1 {
            if let Some((u, v)) = sums.iter().next() {
                outputs[g_idx].single_unit_sum = Some((*v, u.clone()));
            }
        }
        outputs[g_idx].group_totals = sums;
    }
    outputs
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::templates::{CustomTemplate, TemplateParam, WizardKind, builtin_template_metas};

    #[test]
    fn filter_visible_rows_346_fast_and_correct() {
        // beta.4 筛选卡顿回归：346 行切换筛选只过滤已算 evals
        let mut rows = vec![CalcRow::group(0, Specialty::Civil, "砌体工程")];
        for i in 0..345 {
            let mut r = CalcRow::item(
                1,
                Specialty::Civil,
                "",
                format!("W{i:03} 墙段"),
                "1*2",
                "1",
                "m³",
                "",
            );
            if i % 3 == 0 {
                r.review_status = ReviewStatus::Verified;
            }
            rows.push(r);
        }
        let doc = ProjectDoc {
            rows: rows.clone(),
            ..Default::default()
        };
        let evals = evaluate_tree(&doc);
        let t = std::time::Instant::now();
        let mut n = 0;
        for _ in 0..100 {
            n = filter_visible_rows(&rows, &evals, Some(ReviewStatus::Pending), "", None).len();
        }
        let per = t.elapsed() / 100;
        assert_eq!(n, 231); // 230 待核对明细 + 1 分组
        assert!(per.as_micros() < 5000, "筛选路径应<5ms/次，实际 {per:?}");
        assert_eq!(
            filter_visible_rows(&rows, &evals, None, "w001", None).len(),
            2
        );
    }

    #[test]
    fn old_gcsp_json_loads_with_defaults() {
        // beta2 旧文件：无 review_status/locked/mappings/custom_templates/图纸 meta
        let old = r#"{
            "schema_version": 2,
            "project_name": "旧工程",
            "expr_decimals": 4,
            "total_decimals": 3,
            "rows": [
                {"kind":"Group","level":0,"collapsed":false,"specialty":"Civil","var_name":"","name":"土建","formula":"","unit":"","note":""},
                {"kind":"Item","level":1,"collapsed":false,"specialty":"Civil","var_name":"V墙","name":"墙","formula":"10*0.24","unit":"m³","note":"","manual_override":true}
            ],
            "drawings": [{"id":"D01","name":"一层平面","source_sha256":"abc","unit_mm_to_m":true,"payload_json":"{}"}],
            "measurements": []
        }"#;
        let doc = ProjectDoc::from_json_str(old).expect("旧文件应可加载");
        assert_eq!(
            doc.rows[1].review_status,
            ReviewStatus::ManualOverride,
            "manual_override 应提升状态"
        );
        assert_eq!(doc.rows[1].override_reason, "", "旧文件无覆盖原因默认空");
        assert!(doc.diff_records.is_empty(), "旧文件无差异记录默认空");
        assert!(!doc.rows[1].locked);
        assert!(doc.mappings.is_empty() && doc.custom_templates.is_empty());
        assert!(doc.parameters.is_empty(), "旧文件无参数表默认空");
        assert_eq!(doc.rows[1].floor, "");
        // beta.7 旧文件无 location/exclude_from_total：部位空、计入总量
        assert_eq!(doc.rows[1].location, "", "旧文件无部位默认空");
        assert!(!doc.rows[1].exclude_from_total, "旧文件默认计入总量");
        assert_eq!(doc.rows[1].item_code, "");
        assert_eq!(doc.rows[1].item_feature, "");
        assert_eq!(doc.drawings[0].building, "");
        assert_eq!(doc.drawings[0].meta_label(), "一层平面");
        // 旧文件无分幅字段：分幅清单为空、未选定分幅（整图），不报错
        assert!(doc.drawings[0].sheet_scopes.is_empty(), "旧文件分幅默认空");
        assert_eq!(doc.drawings[0].active_sheet_scope, None);
    }

    #[test]
    fn exclude_from_total_group_subtotal_keeps_row_value_and_restores() {
        // beta.7 对账：不计行行量保留显示、不进分组小计；取消后恢复。
        // 部位随行持久化往返，且可被筛选搜索命中
        let mut excluded =
            CalcRow::item(1, Specialty::Civil, "V备选", "备选墙", "10", "1", "m³", "");
        excluded.location = "A区".into();
        excluded.exclude_from_total = true;
        let mut counted = CalcRow::item(1, Specialty::Civil, "", "砌体墙", "6", "1", "m³", "");
        counted.location = "一层".into();
        let mut doc = ProjectDoc {
            rows: vec![
                CalcRow::group(0, Specialty::Civil, "砌体工程"),
                counted,
                excluded,
                // 引用不计行变量的结算行：引用本身照常求值计入
                CalcRow::item(
                    1,
                    Specialty::Civil,
                    "",
                    "引用行",
                    "V备选[备选墙]*0.5",
                    "1",
                    "m³",
                    "",
                ),
            ],
            ..Default::default()
        };
        let evals = evaluate_tree(&doc);
        assert_eq!(evals[2].subtotal, Ok(10.0), "不计行行量保留显示");
        assert!(
            (evals[0].group_totals["m³"] - 11.0).abs() < 1e-9,
            "小计只含 6+引用行 5，不含不计行 10：{:?}",
            evals[0].group_totals
        );
        assert!(!counts_toward_total(&doc.rows[2]));
        assert!(counts_toward_total(&doc.rows[1]));
        // 部位可搜索
        let hits = filter_visible_rows(&doc.rows, &evals, None, "a区", None);
        assert!(hits.contains(&2), "按部位搜索应命中不计行：{hits:?}");
        // 持久化往返：部位/不计标志不丢
        let back = ProjectDoc::from_json_str(&serde_json::to_string(&doc).unwrap()).unwrap();
        assert_eq!(back.rows[2].location, "A区");
        assert!(back.rows[2].exclude_from_total);
        // 取消不计 → 小计恢复含该行
        doc.rows[2].exclude_from_total = false;
        let evals = evaluate_tree(&doc);
        assert!(
            (evals[0].group_totals["m³"] - 21.0).abs() < 1e-9,
            "取消后小计恢复 6+10+5：{:?}",
            evals[0].group_totals
        );
    }

    #[test]
    fn custom_code_overrides_tree_code_and_clearing_restores_auto() {
        // beta.32 编号可编辑：构造器默认空 → 自动编号；
        // 自定义编号（trim 后非空）优先且不扰动其它行自动编号；
        // 清空（空串/纯空白）恢复原自动编号
        let mut doc = ProjectDoc {
            rows: vec![
                CalcRow::group(0, Specialty::Civil, "土建工程"),
                CalcRow::item(1, Specialty::Civil, "", "甲", "1", "1", "m³", ""),
                CalcRow::item(1, Specialty::Civil, "", "乙", "2", "1", "m³", ""),
            ],
            ..Default::default()
        };
        assert!(CalcRow::default().custom_code.is_empty());
        assert!(doc.rows.iter().all(|r| r.custom_code.is_empty()));
        let codes = |doc: &ProjectDoc| {
            evaluate_tree(doc)
                .into_iter()
                .map(|o| o.tree_code)
                .collect::<Vec<_>>()
        };
        assert_eq!(codes(&doc), ["1", "1.1", "1.2"], "默认自动编号");

        doc.rows[0].custom_code = "TJ".into();
        doc.rows[1].custom_code = "  A-01  ".into();
        assert_eq!(
            codes(&doc),
            ["TJ", "A-01", "1.2"],
            "自定义编号优先（trim 后），未改行自动编号不变"
        );
        // 自定义编号随工程文件持久化往返
        let back = ProjectDoc::from_json_str(&serde_json::to_string(&doc).unwrap()).unwrap();
        assert_eq!(back.rows[1].custom_code, "  A-01  ");
        assert_eq!(codes(&back), ["TJ", "A-01", "1.2"]);

        doc.rows[1].custom_code = "   ".into();
        assert_eq!(codes(&doc), ["TJ", "1.1", "1.2"], "纯空白视为清空");
        doc.rows[0].custom_code.clear();
        doc.rows[1].custom_code.clear();
        assert_eq!(codes(&doc), ["1", "1.1", "1.2"], "清空恢复原自动编号");
    }

    #[test]
    fn old_json_without_custom_code_loads_empty_and_uses_auto_code() {
        // beta.32 前旧工程文件：行无 custom_code 字段，应可读且默认空、走自动编号
        let old = r#"{
            "schema_version": 2,
            "project_name": "旧工程",
            "expr_decimals": 4,
            "total_decimals": 3,
            "rows": [
                {"kind":"Group","level":0,"collapsed":false,"specialty":"Civil","var_name":"","name":"土建","formula":"","unit":"","note":""},
                {"kind":"Item","level":1,"collapsed":false,"specialty":"Civil","var_name":"","name":"墙","formula":"10*0.24","unit":"m³","note":""}
            ]
        }"#;
        let doc = ProjectDoc::from_json_str(old).expect("无 custom_code 的旧文件应可加载");
        assert!(doc.rows.iter().all(|r| r.custom_code.is_empty()));
        let codes: Vec<String> = evaluate_tree(&doc)
            .into_iter()
            .map(|o| o.tree_code)
            .collect();
        assert_eq!(codes, ["1", "1.1"], "旧文件行走自动编号");
    }

    #[test]
    fn sheet_scopes_roundtrip_per_drawing() {
        // 分幅随所属图纸保存：两张图纸各带分幅清单与选定下标，
        // .gcsp 往返后完整恢复且不串幅（名称/bounds/楼层/层高/来源全保留）
        let mut doc = ProjectDoc::default();
        doc.drawings.push(SavedCadDrawing {
            id: "D01".into(),
            name: "多层平面".into(),
            sheet_scopes: vec![
                SheetScopeRecord {
                    name: "分幅1".into(),
                    bounds: (500.0, 500.0, 15500.0, 10500.0),
                    floor: "1F".into(),
                    storey_height_m: Some(3.6),
                    floor_count: Some(3),
                    source: "图框分幅".into(),
                },
                SheetScopeRecord {
                    name: "框选2".into(),
                    bounds: (20500.0, 500.0, 35500.0, 10500.0),
                    floor: "2F".into(),
                    storey_height_m: None,
                    floor_count: None,
                    source: "框选".into(),
                },
            ],
            active_sheet_scope: Some(1),
            ..Default::default()
        });
        doc.drawings.push(SavedCadDrawing {
            id: "D02".into(),
            name: "详图".into(),
            sheet_scopes: vec![SheetScopeRecord {
                name: "分幅1".into(),
                bounds: (0.0, 0.0, 8000.0, 6000.0),
                floor: String::new(),
                storey_height_m: Some(3.0),
                floor_count: None,
                source: "自动聚类".into(),
            }],
            active_sheet_scope: None,
            ..Default::default()
        });
        let txt = serde_json::to_string(&doc).unwrap();
        let back = ProjectDoc::from_json_str(&txt).unwrap();
        assert_eq!(back.drawings[0].sheet_scopes, doc.drawings[0].sheet_scopes);
        assert_eq!(back.drawings[0].active_sheet_scope, Some(1));
        assert_eq!(back.drawings[1].sheet_scopes, doc.drawings[1].sheet_scopes);
        assert_eq!(back.drawings[1].active_sheet_scope, None);
        // 分幅记录字段缺省（手工改过的 .gcsp）也能读，缺项取默认
        let partial = r#"{"schema_version":2,"project_name":"x","expr_decimals":4,
            "total_decimals":3,"rows":[],"drawings":[{"id":"D01","name":"图",
            "source_sha256":"","unit_mm_to_m":true,"payload_json":"{}",
            "sheet_scopes":[{"name":"分幅1","bounds":[0.0,0.0,10.0,20.0]}],
            "active_sheet_scope":0}]}"#;
        let doc = ProjectDoc::from_json_str(partial).expect("分幅字段缺省应可加载");
        assert_eq!(doc.drawings[0].sheet_scopes[0].floor, "");
        assert_eq!(doc.drawings[0].sheet_scopes[0].storey_height_m, None);
        assert_eq!(doc.drawings[0].sheet_scopes[0].floor_count, None);
        assert_eq!(doc.drawings[0].sheet_scopes[0].source, "");
        assert_eq!(doc.drawings[0].active_sheet_scope, Some(0));
    }

    #[test]
    fn new_fields_roundtrip() {
        let mut doc = ProjectDoc::default();
        doc.rows[2].review_status = ReviewStatus::Verified;
        doc.rows[2].locked = true;
        doc.rows[3].mark_manual_override("图纸标注与量测不符，按现场签证");
        doc.rows[3].mark_manual_override(""); // 空原因不得清空已有审计信息
        doc.rows[2].floor = "一层".into();
        doc.rows[2].item_code = "010501001001".into();
        doc.rows[2].item_feature = "C30商砼".into();
        doc.set_parameter("层高", 3.3).unwrap();
        doc.mappings.push(MappingRule {
            id: "M1".into(),
            layer_pattern: "WALL*".into(),
            block_pattern: String::new(),
            category: "墙".into(),
            specialty: Specialty::Civil,
            item_name: "砌体墙".into(),
            unit: "m³".into(),
            formula_template: "{value}*0.24[墙厚]".into(),
            note: String::new(),
        });
        doc.custom_templates.push(CustomTemplate {
            id: "T1".into(),
            name: "自定义板".into(),
            specialty: Specialty::Civil,
            scope: "矩形板".into(),
            assumptions: vec!["不扣洞".into()],
            version: "1.1".into(),
            unit: "m³".into(),
            formula_template: "{长}*{宽}*{厚}".into(),
            params: vec![
                TemplateParam::new("长", "长", "6", "m"),
                TemplateParam::new("宽", "宽", "4", "m"),
                TemplateParam::new("厚", "厚", "0.12", "m"),
            ],
            note: String::new(),
        });
        doc.drawings.push(SavedCadDrawing {
            id: "D01".into(),
            name: "一层平面".into(),
            source_sha256: String::new(),
            unit_mm_to_m: true,
            payload_json: "{}".into(),
            building: "1#楼".into(),
            floor: "一层".into(),
            discipline: "建筑".into(),
            sheet_no: "建施-101".into(),
            revision: "A".into(),
            sheet_scopes: Vec::new(),
            active_sheet_scope: None,
            ignore_zones: Vec::new(),
        });
        let txt = serde_json::to_string(&doc).unwrap();
        let back = ProjectDoc::from_json_str(&txt).unwrap();
        assert_eq!(back.rows[2].review_status, ReviewStatus::Verified);
        assert!(back.rows[3].manual_override);
        assert_eq!(back.rows[3].review_status, ReviewStatus::ManualOverride);
        assert_eq!(
            back.rows[3].override_reason,
            "图纸标注与量测不符，按现场签证"
        );
        assert_eq!(back.rows[2].floor, "一层");
        assert_eq!(back.rows[2].item_code, "010501001001");
        assert_eq!(back.rows[2].item_feature, "C30商砼");
        assert_eq!(back.parameter_value("层高"), Some(3.3));
        assert_eq!(back.parameter_value("墙厚"), Some(0.24));
        assert!(back.rows[2].locked);
        assert!(
            back.mappings
                .iter()
                .any(|m| m.id == "M1" && m.category == "墙")
        );
        assert_eq!(back.custom_templates[0].params[2].name, "厚");
        assert_eq!(back.custom_templates[0].params[2].default_value, "0.12");
        assert_eq!(back.custom_templates[0].version, "1.1");
        assert_eq!(back.drawings[0].sheet_no, "建施-101");
        assert_eq!(
            back.drawings[0].meta_label(),
            "1#楼 / 一层 / 建筑 / 建施-101 / A"
        );
    }

    #[test]
    fn mapping_match_and_build_row() {
        let rule = MappingRule {
            layer_pattern: "wall-*".into(),
            category: "墙".into(),
            item_name: "砌体墙工程量".into(),
            unit: "m³".into(),
            formula_template: "{value}*0.24[墙厚]".into(),
            ..Default::default()
        };
        assert!(rule.matches("WALL-240", None));
        assert!(!rule.matches("COLUMN", None));
        let meas = MeasurementRecord {
            id: "D01_M001".into(),
            drawing_id: "D01".into(),
            layer: "WALL-240".into(),
            kind: MeasureKind::Area,
            raw_value: 30.0,
            unit: "m²".into(),
            label: "墙面".into(),
        };
        let row = rule.build_row(2, &meas).unwrap();
        assert_eq!(row.formula, "D01_M001*0.24[墙厚]");
        assert_eq!(row.source_measurement_id.as_deref(), Some("D01_M001"));
        assert_eq!(row.review_status, ReviewStatus::Pending);
        // beta.19 评审实测：墙闭合环面积量测套 {LEN}[墙长] 曾生成
        // 0[墙长]*层高*墙厚=0 的假行；现必须报错不建行
        let wall_rule = MappingRule {
            layer_pattern: "WALL".into(),
            category: "墙".into(),
            item_name: "墙体砌筑体积".into(),
            unit: "m³".into(),
            formula_template: "{LEN}[墙长]*3.0[层高]*0.24[墙厚]".into(),
            ..Default::default()
        };
        let err = wall_rule.build_row(2, &meas).unwrap_err();
        assert!(err.contains("LEN") && err.contains("面积"), "{err}");
    }

    #[test]
    fn custom_template_and_wizard_metadata() {
        let t = CustomTemplate {
            name: "板".into(),
            unit: "m³".into(),
            formula_template: "{1}*{2}".into(),
            params: vec![
                TemplateParam::new("长", "长", "6", ""),
                TemplateParam::new("宽", "宽", "4", ""),
            ],
            ..Default::default()
        };
        t.validate().unwrap();
        let rows = t.build_rows(1, &["5".into(), String::new()]);
        assert_eq!(rows[0].formula, "5*4");
        assert_eq!(rows[0].review_status, ReviewStatus::FormulaOnly);
        assert_eq!(t.metadata().version, "1.0");

        let metas = builtin_template_metas();
        assert_eq!(metas.len(), 16);
        assert!(
            metas
                .iter()
                .all(|m| !m.scope.is_empty() && !m.assumptions.is_empty() && m.version == "1.0")
        );
        let rows = WizardKind::BrickWall.build_rows(
            2,
            &[
                "42".into(),
                "3".into(),
                "0.24".into(),
                "3".into(),
                "10".into(),
            ],
        );
        assert_eq!(rows[0].review_status, ReviewStatus::FormulaOnly);
    }

    #[test]
    fn mapping_apply_formula_and_validate() {
        let mut rule = MappingRule {
            id: "M2".into(),
            layer_pattern: "WALL*".into(),
            block_pattern: "DOOR-*".into(),
            category: "墙".into(),
            item_name: "砌体墙工程量".into(),
            unit: "m³".into(),
            formula_template: "({LEN}[墙长]*3[墙高]-{AREA}[扣洞])*{COUNT}[段数]*0.24[墙厚]".into(),
            ..Default::default()
        };
        validate_mapping(&rule).unwrap();
        rule.validate().unwrap();
        assert_eq!(
            apply_mapping_formula(&rule, 42.5, 13.8, 2.0),
            "(42.5[墙长]*3[墙高]-13.8[扣洞])*2[段数]*0.24[墙厚]"
        );
        assert_eq!(
            rule.apply_formula(42.5, 13.8, 2.0),
            apply_mapping_formula(&rule, 42.5, 13.8, 2.0)
        );
        // 大小写不敏感 + 中文别名 + 旧 {value} 取主量测值（第一个非零）
        rule.formula_template = "{len}+{面积}+{数量}+{value}".into();
        assert_eq!(apply_mapping_formula(&rule, 0.0, 30.0, 4.0), "0+30+4+30");
        // 空模板取主量测值；负数加括号；非有限值回退 0
        rule.formula_template = String::new();
        assert_eq!(apply_mapping_formula(&rule, 0.0, 0.0, 7.0), "7");
        rule.formula_template = "5-{LEN}+{AREA}".into();
        assert_eq!(
            apply_mapping_formula(&rule, -2.5, f64::NAN, 0.0),
            "5-(-2.5)+0"
        );
        // 未知占位原样保留且校验报错
        rule.formula_template = "{FOO}*2".into();
        assert_eq!(apply_mapping_formula(&rule, 1.0, 1.0, 1.0), "{FOO}*2");
        assert!(validate_mapping(&rule).unwrap_err().contains("FOO"));

        // 校验失败情形
        let base = MappingRule {
            layer_pattern: "WALL*".into(),
            category: "墙".into(),
            item_name: "砌体墙".into(),
            unit: "m³".into(),
            formula_template: "{LEN}*0.24".into(),
            ..Default::default()
        };
        assert!(validate_mapping(&base).is_ok());
        let mut r = base.clone();
        r.layer_pattern.clear();
        assert!(validate_mapping(&r).is_err(), "图层/图块模式不能全空");
        let mut r = base.clone();
        r.category = "  ".into();
        assert!(validate_mapping(&r).is_err());
        let mut r = base.clone();
        r.item_name.clear();
        assert!(validate_mapping(&r).is_err());
        let mut r = base.clone();
        r.unit.clear();
        assert!(validate_mapping(&r).is_err());
        let mut r = base.clone();
        r.formula_template = "{LEN**2".into();
        assert!(validate_mapping(&r).is_err(), "占位未闭合");
        let mut r = base.clone();
        r.formula_template = "{}*2".into();
        assert!(validate_mapping(&r).is_err(), "空占位");
        let mut r = base.clone();
        r.formula_template = "{LEN}**2".into();
        assert!(validate_mapping(&r).is_err(), "公式语法错误");
        let mut r = base.clone();
        r.formula_template = String::new();
        assert!(validate_mapping(&r).is_ok(), "空公式=直接取主量测值");
    }

    #[test]
    fn mapping_block_pattern_wildcard_and_kind_render() {
        let rule = MappingRule {
            block_pattern: "door-*".into(),
            category: "门窗".into(),
            item_name: "门窗樘数".into(),
            unit: "樘".into(),
            formula_template: "{COUNT}[樘]+{AREA}[面积]".into(),
            ..Default::default()
        };
        assert!(rule.matches("ANY", Some("DOOR-0921")));
        assert!(!rule.matches("ANY", Some("WIN-1515")));
        assert!(!rule.matches("ANY", None));
        let meas = MeasurementRecord {
            id: "D01_M009".into(),
            drawing_id: "D01".into(),
            layer: "DOOR".into(),
            kind: MeasureKind::Count,
            raw_value: 6.0,
            unit: "樘".into(),
            label: "门".into(),
        };
        // beta.19：占位类型不匹配（COUNT 量测套 {AREA}）直接报错不替 0；
        // 校验层同样拒绝樘公式混加面积：洞口面积只作扣减量测
        let err = rule.build_row(1, &meas).unwrap_err();
        assert!(err.contains("AREA") && err.contains("不以 0 代替"), "{err}");
        assert!(validate_mapping(&rule).unwrap_err().contains("不得混加"));
        // 修正为纯 {COUNT} 后校验通过，公式只引用个数量测
        let fixed = MappingRule {
            formula_template: "{COUNT}[樘数]".into(),
            ..rule.clone()
        };
        validate_mapping(&fixed).unwrap();
        assert_eq!(fixed.build_row(1, &meas).unwrap().formula, "D01_M009[樘数]");
        assert_eq!(fixed.build_row(1, &meas).unwrap().unit, "樘");
    }

    #[test]
    fn settlement_units_and_default_mappings() {
        // 口径分类：墙/柱/梁 m³，门窗樘，抹灰/模板/地面/墙面 m²
        assert_eq!(settlement_unit_for("墙", "砌体墙工程量"), Some("m³"));
        assert_eq!(settlement_unit_for("柱", "柱混凝土"), Some("m³"));
        assert_eq!(settlement_unit_for("梁", "梁混凝土"), Some("m³"));
        assert_eq!(settlement_unit_for("门窗", "门窗工程量"), Some("樘"));
        assert_eq!(settlement_unit_for("门", "入户门"), Some("樘"));
        assert_eq!(
            settlement_unit_for("墙", "墙面抹灰"),
            Some("m²"),
            "抹灰优先于墙"
        );
        assert_eq!(settlement_unit_for("柱", "柱模板（接触面积）"), Some("m²"));
        assert_eq!(settlement_unit_for("地面", "地面铺贴"), Some("m²"));
        // beta.31：踢脚按面积 m²（汇总行/逐间子行），长度中间量不强制
        assert_eq!(settlement_unit_for("", "踢脚线汇总"), Some("m²"));
        assert_eq!(settlement_unit_for("", "客厅踢脚线"), Some("m²"));
        assert_eq!(settlement_unit_for("", "踢脚线长度"), None);
        assert_eq!(settlement_unit_for("", "地面汇总"), Some("m²"));
        assert_eq!(settlement_unit_for("", "墙面汇总"), Some("m²"));
        assert_eq!(
            settlement_unit_for("墙", "砌体墙（扣门窗）"),
            Some("m³"),
            "扣门窗不算门窗项"
        );
        assert_eq!(settlement_unit_for("门窗", "门窗过梁"), Some("m³"));
        assert_eq!(settlement_unit_for("钢筋", "梁/柱纵筋"), None, "钢筋不强制");
        assert_eq!(settlement_unit_for("水电", "给水管"), None);
        assert_eq!(normalize_unit("m3"), "m³");
        assert_eq!(normalize_unit("㎡"), "m²");

        // 默认映射全部通过校验且口径正确；匹配优先级：抹灰图层不被墙截走
        let defaults = default_mappings();
        for m in &defaults {
            validate_mapping(m).unwrap_or_else(|e| panic!("默认映射 {} 应合法: {e}", m.id));
        }
        let doc = ProjectDoc::default();
        assert_eq!(doc.mappings.len(), defaults.len());
        assert_eq!(doc.find_mapping("墙面抹灰层", None).unwrap().unit, "m²");
        assert_eq!(doc.find_mapping("WALL-240", None).unwrap().unit, "m³");
        assert_eq!(doc.find_mapping("柱模板层", None).unwrap().unit, "m²");
        let dw = doc.find_mapping("门窗层", None).unwrap();
        assert_eq!(dw.unit, "樘");
        assert_eq!(dw.formula_template, "{COUNT}[樘数]");
        assert_eq!(doc.find_mapping("BEAM-KL1", None).unwrap().unit, "m³");

        // 按类别取默认模板（存映射入口）：墙/梁不再误填 m²，门窗纯 COUNT
        let wall = default_mapping_for_category("墙体", "A-WALL").unwrap();
        assert_eq!(wall.unit, "m³");
        assert_eq!(wall.layer_pattern, "A-WALL");
        assert_eq!(default_mapping_for_category("梁", "KL").unwrap().unit, "m³");
        let door = default_mapping_for_category("门窗", "DOOR").unwrap();
        assert_eq!(door.unit, "樘");
        assert_eq!(door.formula_template, "{COUNT}[樘数]");
        assert!(default_mapping_for_category("轴线", "AXIS").is_none());

        // 校验强制口径：墙填 m²、门窗填 m²、抹灰填 m³、门窗空公式都拒绝
        let mut bad = wall.clone();
        bad.id = "X".into();
        bad.unit = "m²".into();
        assert!(validate_mapping(&bad).unwrap_err().contains("m³"));
        let mut bad_dw = door.clone();
        bad_dw.layer_pattern = "DOOR*".into();
        bad_dw.unit = "m²".into();
        bad_dw.formula_template = "{AREA}".into();
        assert!(validate_mapping(&bad_dw).unwrap_err().contains("樘"));
        bad_dw.unit = "樘".into();
        bad_dw.formula_template = String::new();
        assert!(validate_mapping(&bad_dw).unwrap_err().contains("{COUNT}"));
        bad_dw.formula_template = "{value}".into();
        assert!(validate_mapping(&bad_dw).unwrap_err().contains("不得混加"));

        // beta.31 核查：映射单位为空 + 墙面积量测，不得回退量测单位
        // 生成「砌体墙 m²」——按结算口径回退 m³；抹灰空单位回退 m²
        let area_meas = MeasurementRecord {
            id: "D01_M100".into(),
            drawing_id: "D01".into(),
            layer: "WALL".into(),
            kind: MeasureKind::Area,
            raw_value: 30.0,
            unit: "m²".into(),
            label: "墙面毛面积".into(),
        };
        let mut no_unit_wall = wall.clone();
        no_unit_wall.unit = String::new();
        no_unit_wall.formula_template = "{AREA}[墙面毛面积]*墙厚[墙厚]".into();
        assert_eq!(no_unit_wall.build_row(1, &area_meas).unwrap().unit, "m³");
        let mut no_unit_plaster = default_mapping_for_category("墙面抹灰", "A-PLASTER").unwrap();
        no_unit_plaster.unit = String::new();
        assert_eq!(no_unit_plaster.build_row(1, &area_meas).unwrap().unit, "m²");

        // 旧工程映射为空时可补齐默认
        let mut old = ProjectDoc {
            mappings: Vec::new(),
            ..Default::default()
        };
        assert!(old.ensure_default_mappings());
        assert!(!old.ensure_default_mappings());
    }

    #[test]
    fn old_mapping_and_template_fields_json_compat() {
        // 旧工程：mappings 用 block_name/component，custom_templates 用 fields
        let old = r#"{
            "schema_version": 2, "project_name": "旧工程",
            "expr_decimals": 4, "total_decimals": 3, "rows": [],
            "mappings": [{"id":"M1","layer_pattern":"WALL*","block_name":"DOOR-1",
                "component":"墙","specialty":"Civil","item_name":"砌体墙","unit":"m³",
                "formula_template":"{value}*0.24","note":""}],
            "custom_templates": [{"id":"T1","name":"板","specialty":"Civil","unit":"m³",
                "formula_template":"{长}*{宽}*{厚}",
                "fields":[{"label":"长","default_value":"6","unit":"m"},
                          {"label":"宽","default_value":"4","unit":"m"},
                          {"label":"厚","default_value":"0.12","unit":"m"}]}]
        }"#;
        let doc = ProjectDoc::from_json_str(old).expect("旧字段名应可加载");
        assert_eq!(doc.mappings[0].block_pattern, "DOOR-1");
        assert_eq!(doc.mappings[0].category, "墙");
        let tpl = &doc.custom_templates[0];
        assert_eq!(tpl.params.len(), 3);
        assert_eq!(tpl.params[0].name, "长", "旧 fields 的 label 充当参数名");
        assert_eq!(tpl.params[2].default_value, "0.12");
        assert_eq!(tpl.render_formula(&[]), "6*4*0.12");
        tpl.validate().unwrap();
        // 重新保存后写新字段名
        let txt = serde_json::to_string(&doc).unwrap();
        assert!(txt.contains("\"block_pattern\"") && txt.contains("\"category\""));
        assert!(txt.contains("\"params\"") && !txt.contains("\"fields\""));
    }

    #[test]
    fn calc_row_seg_record_serde_compat() {
        // 旧行 JSON 无 seg 字段 -> None，不臆造段几何
        let mut row = CalcRow::item(
            3,
            Specialty::Civil,
            "",
            "W001 240厚 砌体墙 长8.00m",
            "MAX(0,1)",
            "1",
            "m³",
            "",
        );
        let mut v = serde_json::to_value(&row).unwrap();
        v.as_object_mut().unwrap().remove("seg");
        let back: CalcRow = serde_json::from_value(v).unwrap();
        assert!(back.seg.is_none());
        // 新记录往返：几何/人工状态/拆分来源完整保留
        row.seg = Some(WallSegmentRecord {
            id: "W001a".into(),
            a: Some((0.0, 0.0)),
            b: Some((4000.0, 0.0)),
            drawing_id: "D01".into(),
            scope_tag: "一层#abc".into(),
            length_m: 4.0,
            thickness_m: 0.24,
            height_m: Some(2.5),
            confirmed: true,
            manual_deduction_m3: 0.1,
            manual_deduction_note: "洞口".into(),
            manual_deduction_kind: ManualDeductionKind::DoorWindow,
            manual_deduction_source_key: "C1515".into(),
            auto_deductions: vec![AutoDeductionDetail::new(
                AutoDeductionKind::TieColumn,
                0.0864,
                true,
                "tie-column:group:240",
            )],
            opening_deduction_completeness: OpeningDeductionCompleteness::Complete,
            split_parent: "W001".into(),
            rule_version: "v1".into(),
            param_snapshot: "层高=5.5m 梁高=0.6m".into(),
            updated_at: "2026-12-29 21:00".into(),
            verified_at: "2026-12-29 21:05".into(),
            ..Default::default()
        });
        let back: CalcRow = serde_json::from_str(&serde_json::to_string(&row).unwrap()).unwrap();
        let seg = back.seg.unwrap();
        assert!(seg.has_geometry());
        assert_eq!(seg.split_parent, "W001");
        assert_eq!(seg.manual_deduction_m3, 0.1);
        // E2/E3/E4 新字段往返保留
        assert_eq!(seg.manual_deduction_kind, ManualDeductionKind::DoorWindow);
        assert_eq!(seg.manual_deduction_source_key, "C1515");
        assert_eq!(seg.auto_deductions.len(), 1);
        assert!(seg.auto_deductions[0].apportioned);
        assert_eq!(
            seg.opening_deduction_completeness,
            OpeningDeductionCompleteness::Complete
        );
        // 规则版本/参数快照/时间戳往返保留
        assert_eq!(seg.rule_version, WALL_SEGMENT_RULE_VERSION);
        assert_eq!(seg.param_snapshot, "层高=5.5m 梁高=0.6m");
        assert_eq!(seg.updated_at, "2026-12-29 21:00");
        assert_eq!(seg.verified_at, "2026-12-29 21:05");
        // 段记录旧 JSON 缺字段默认填充（旧 .gcsp 兼容）
        let seg: WallSegmentRecord = serde_json::from_str(r#"{"id":"W002"}"#).unwrap();
        assert!(!seg.has_geometry() && !seg.confirmed && seg.flags.is_empty());
        assert_eq!(seg.manual_deduction_kind, ManualDeductionKind::Other);
        assert_eq!(seg.manual_deduction_source_key, "");
        assert!(seg.auto_deductions.is_empty());
        assert_eq!(
            seg.opening_deduction_completeness,
            OpeningDeductionCompleteness::Unknown
        );
        // 旧 .gcsp 无人工改墙厚字段：默认 None，有效厚=图示厚
        assert_eq!(seg.manual_thickness_m, None);
        assert_eq!(seg.effective_thickness_m(), seg.thickness_m);
        // 旧 .gcsp 无规则版本/参数快照/时间戳字段：默认空串可加载
        assert_eq!(seg.rule_version, "");
        assert_eq!(seg.param_snapshot, "");
        assert_eq!(seg.updated_at, "");
        assert_eq!(seg.verified_at, "");
    }

    #[test]
    fn seg_formula_manual_height_halve() {
        let f = "MAX(0,D01_M001[墙段W001中心线长]*(5.5[层高]-0.6[梁高])*0.24[墙厚240]-0.4536[扣本段门窗洞口体积]-0.1[扣本段柱重叠体积])";
        // 高度因子提取/替换/还原
        assert_eq!(
            seg_formula_height_expr(f).as_deref(),
            Some("(5.5[层高]-0.6[梁高])")
        );
        let f2 = seg_formula_set_height_expr(f, "2.5[逐段墙高]");
        assert!(f2.contains("*2.5[逐段墙高]*0.24[墙厚240]"), "{f2}");
        assert_eq!(seg_formula_set_height_expr(&f2, "(5.5[层高]-0.6[梁高])"), f);
        // 人工扣减：新增、改值不重复、清除
        let f3 = seg_formula_set_manual_deduction(f, 0.2);
        assert!(f3.ends_with("-0.2[人工扣减])"), "{f3}");
        let f4 = seg_formula_set_manual_deduction(&f3, 0.05);
        assert_eq!(f4.matches("[人工扣减]").count(), 1);
        assert!(f4.ends_with("-0.05[人工扣减])"), "{f4}");
        assert_eq!(seg_formula_set_manual_deduction(&f4, 0.0), f);
        // 拆分减半：扣减减半，梁高不减半
        let fh = seg_formula_halve_deductions(&f3);
        assert!(fh.contains("-0.2268[扣本段门窗洞口体积]"), "{fh}");
        assert!(fh.contains("-0.05[扣本段柱重叠体积]"), "{fh}");
        assert!(fh.contains("-0.1[人工扣减]"), "{fh}");
        assert!(fh.contains("(5.5[层高]-0.6[梁高])"), "{fh}");
        // 非逐笔公式不误改高度
        assert_eq!(seg_formula_height_expr("1+2"), None);
        assert_eq!(seg_formula_set_height_expr("1+2", "3"), "1+2");
        // 改墙厚 240→200：墙厚因子替换、洞口扣减按 200/240
        // 换算（0.4536→0.378），柱重叠不缩放；高度因子仍可提取
        let ft = seg_formula_set_thickness(f, 0.24, 0.20, true).unwrap();
        assert!(ft.contains("*0.2[墙厚200·逐段改厚]"), "{ft}");
        assert!(ft.contains("-0.378[扣本段门窗洞口体积]"), "{ft}");
        assert!(ft.contains("-0.1[扣本段柱重叠体积]"), "{ft}");
        assert_eq!(
            seg_formula_height_expr(&ft).as_deref(),
            Some("(5.5[层高]-0.6[梁高])")
        );
        // 恢复图示厚 200→240：洞口扣减换算回原值、注释去改厚标记
        let fb = seg_formula_set_thickness(&ft, 0.20, 0.24, false).unwrap();
        assert_eq!(fb, f);
        // 非逐笔公式/无效墙厚不误改
        assert_eq!(seg_formula_set_thickness("1+2", 0.24, 0.2, true), None);
        assert_eq!(seg_formula_set_thickness(f, 0.0, 0.2, true), None);
    }
}

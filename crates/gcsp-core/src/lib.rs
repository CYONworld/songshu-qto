pub mod check;
pub mod diff;
pub mod formula;
pub mod templates;

pub use check::{check_project, Issue, IssueKind, IssueSeverity};
pub use diff::{apply_measurement_diff, diff_measurements, AffectedRow, DiffKind, MeasurementDiff};
pub use templates::{CustomTemplate, TemplateField, TemplateMeta};

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash, Default)]
pub enum Specialty { #[default] Civil, Mep, Decoration, Rebar }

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
pub enum RowKind { Group, Item }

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
pub enum MeasureKind { #[default] Length, Area, Count }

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
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MeasurementRecord {
    pub id: String,          // 例如 "D01_M001"，同时作为公式稳定引用变量
    pub drawing_id: String,  // 例如 "D01"
    pub layer: String,
    pub kind: MeasureKind,
    pub raw_value: f64,      // 已按图纸单位换算后的数值
    pub unit: String,
    pub label: String,       // 可读来源说明，例如 "D01 / ROOM / 闭合#1 / 面积"
}

/// 持久化二维图纸快照（序列化进 .gcsp，跨电脑/重开完整恢复）
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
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
        if parts.is_empty() { self.name.clone() } else { parts.join(" / ") }
    }
}

/// 图层/图块 → 构件 → 清单项 映射模板（持久化到 .gcsp 的 ProjectDoc.mappings）。
/// 重导/批量生成计算行时按图层名（支持 `*` 通配）与图块名匹配。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MappingRule {
    #[serde(default)]
    pub id: String,
    /// 图层名模式，`*` 为通配，空 = 任意图层；大小写不敏感
    #[serde(default)]
    pub layer_pattern: String,
    /// 图块名（精确匹配，大小写不敏感），空 = 不限图块
    #[serde(default)]
    pub block_name: String,
    /// 构件，如 "墙" / "柱" / "梁" / "门窗"
    #[serde(default)]
    pub component: String,
    #[serde(default)]
    pub specialty: Specialty,
    /// 清单项名称，如 "砌体墙工程量"
    #[serde(default)]
    pub item_name: String,
    #[serde(default)]
    pub unit: String,
    /// 公式模板，`{value}` / `{测量值}` / `{id}` 替换为量测变量 id；空 = 直接引用量测值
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
        let want_block = self.block_name.trim();
        if want_block.is_empty() {
            return true;
        }
        match block_name {
            Some(b) => b.trim().eq_ignore_ascii_case(want_block),
            None => false,
        }
    }

    /// 把公式模板中的占位符替换为量测变量 id（如 "D01_M001"）。
    pub fn render_formula(&self, measurement_id: &str) -> String {
        let t = self.formula_template.trim();
        if t.is_empty() {
            return measurement_id.to_string();
        }
        t.replace("{value}", measurement_id)
            .replace("{测量值}", measurement_id)
            .replace("{id}", measurement_id)
    }

    /// 按本映射 + 一条量测生成计算行（带来源追溯，状态待核对）。
    pub fn build_row(&self, level: u8, meas: &MeasurementRecord) -> CalcRow {
        let name = if !self.item_name.trim().is_empty() {
            self.item_name.trim().to_string()
        } else if !self.component.trim().is_empty() {
            self.component.trim().to_string()
        } else {
            meas.label.clone()
        };
        let unit = if self.unit.trim().is_empty() { meas.unit.clone() } else { self.unit.clone() };
        let mut row = CalcRow::item_from_measurement(
            level,
            self.specialty,
            name,
            self.render_formula(&meas.id),
            unit,
            self.note.clone(),
            meas,
        );
        row.review_status = ReviewStatus::Pending;
        row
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CalcRow {
    pub kind: RowKind,
    pub level: u8,
    pub collapsed: bool,
    pub specialty: Specialty,
    pub var_name: String,
    pub name: String,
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
    /// 核对状态，旧文件默认待核对；旧文件 manual_override=true 时加载自动提升为手动覆盖
    #[serde(default)]
    pub review_status: ReviewStatus,
    /// 锁定后不应被编辑/重导静默覆盖，旧文件默认未锁定
    #[serde(default)]
    pub locked: bool,
}

impl Default for CalcRow {
    fn default() -> Self {
        Self {
            kind: RowKind::Item, level: 0, collapsed: false, specialty: Specialty::Civil,
            var_name: String::new(), name: String::new(), formula: String::new(),
            count_expr: default_count(), unit: String::new(), note: String::new(),
            source_measurement_id: None, source_label: None, manual_override: false,
            review_status: ReviewStatus::Pending, locked: false,
        }
    }
}

fn default_count() -> String { "1".into() }
fn default_schema_ver() -> u32 { 2 }

impl CalcRow {
    pub fn group(level: u8, specialty: Specialty, name: impl Into<String>) -> Self {
        Self {
            kind: RowKind::Group, level: level.min(3), collapsed: false, specialty,
            var_name: String::new(), name: name.into(), formula: String::new(),
            count_expr: String::new(), unit: String::new(), note: String::new(),
            source_measurement_id: None, source_label: None, manual_override: false,
            review_status: ReviewStatus::Pending, locked: false,
        }
    }

    pub fn item(
        level: u8, specialty: Specialty, var_name: impl Into<String>, name: impl Into<String>,
        formula: impl Into<String>, count_expr: impl Into<String>, unit: impl Into<String>, note: impl Into<String>,
    ) -> Self {
        Self {
            kind: RowKind::Item, level: level.min(3), collapsed: false, specialty,
            var_name: var_name.into(), name: name.into(), formula: formula.into(),
            count_expr: count_expr.into(), unit: unit.into(), note: note.into(),
            source_measurement_id: None, source_label: None, manual_override: false,
            review_status: ReviewStatus::Pending, locked: false,
        }
    }

    pub fn item_from_measurement(
        level: u8, specialty: Specialty, name: impl Into<String>,
        formula: impl Into<String>, unit: impl Into<String>, note: impl Into<String>,
        meas: &MeasurementRecord,
    ) -> Self {
        Self {
            kind: RowKind::Item, level: level.min(3), collapsed: false, specialty,
            var_name: String::new(), name: name.into(), formula: formula.into(),
            count_expr: "1".into(), unit: unit.into(), note: note.into(),
            source_measurement_id: Some(meas.id.clone()),
            source_label: Some(meas.label.clone()),
            manual_override: false,
            review_status: ReviewStatus::Pending, locked: false,
        }
    }
}

impl CalcRow {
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

    pub fn is_editable(&self) -> bool { !self.locked }

    /// 重导/批量更新时是否必须人工确认（手动覆盖或已锁定，不得静默覆盖）。
    pub fn requires_manual_confirm(&self) -> bool {
        self.manual_override || self.locked || self.review_status == ReviewStatus::ManualOverride
    }
}

pub fn builtin_constants() -> Vec<(&'static str, f64, &'static str)> {
    vec![
        ("Φ6", 0.222, "kg/m"), ("Φ8", 0.395, "kg/m"), ("Φ10", 0.617, "kg/m"),
        ("Φ12", 0.888, "kg/m"), ("Φ14", 1.208, "kg/m"), ("Φ16", 1.578, "kg/m"),
        ("Φ18", 1.998, "kg/m"), ("Φ20", 2.466, "kg/m"), ("Φ22", 2.984, "kg/m"),
        ("Φ25", 3.853, "kg/m"),
    ]
}

#[derive(Debug, Clone, Serialize, Deserialize)]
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
}

impl ProjectDoc {
    pub fn from_json_str(txt: &str) -> Result<Self, String> {
        let mut doc = serde_json::from_str::<ProjectDoc>(txt)
            .map_err(|e| format!("无法识别的工程文件格式: {e}"))?;
        if doc.schema_version < 2 {
            doc.schema_version = 2;
        }
        // 旧文件兼容：只有 manual_override 布尔、没有 review_status 时提升状态
        for row in &mut doc.rows {
            if row.manual_override && row.review_status == ReviewStatus::Pending {
                row.review_status = ReviewStatus::ManualOverride;
            }
        }
        Ok(doc)
    }

    /// 按图层/图块找第一条匹配的映射模板。
    pub fn find_mapping(&self, layer: &str, block_name: Option<&str>) -> Option<&MappingRule> {
        self.mappings.iter().find(|m| m.matches(layer, block_name))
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
            mappings: Vec::new(),
            custom_templates: Vec::new(),
            rows: vec![
                CalcRow::group(0, Specialty::Civil, "土建工程"),
                CalcRow::group(1, Specialty::Civil, "基础与砌体工程"),
                CalcRow::item(2, Specialty::Civil, "V独基", "独立基础混凝土", "(2.4*2.4*0.3[下阶] + PRISMOID(2.4,2.4,0.8,0.8,0.25)[棱台]) * 6[6个基础]", "1", "m³", "C30商砼，6个相同独基"),
                CalcRow::item(2, Specialty::Civil, "V外墙", "一层外墙砌筑", "((12.6+8.4)*2*3.0[毛墙] - 1.5*2.1[门] - 1.8*1.5*4[窗]) * 0.24[240墙厚]", "1", "m³", "240砖墙，扣除门窗洞口"),
                CalcRow::group(0, Specialty::Mep, "水电安装工程"),
                CalcRow::item(1, Specialty::Mep, "V保温", "给水管橡塑保温", "PIPE_INSU(0.108[外径],0.03[厚],45.5[水平]+3.6*2[立管])", "1", "m³", "按1.033绝热规范系数"),
                CalcRow::item(1, Specialty::Mep, "L照明", "照明穿线 BV-2.5", "(36.4[平面] + (3.2-1.3)*5[开关立管] + 0.5*2[预留]) * 3[3根线]", "1", "m", "平面+竖向立管+配电箱预留"),
                CalcRow::group(0, Specialty::Decoration, "室内装修工程"),
                CalcRow::item(1, Specialty::Decoration, "S客厅", "客厅地面面积", "5.4*4.2[主客厅] + 1.2*2.4[过道]", "1", "m²", "供下方找平层引用"),
                CalcRow::item(1, Specialty::Decoration, "V找平", "客厅砂浆找平层", "S客厅 * 0.03[30mm厚] * 1.02[2%损耗]", "1", "m³", "自动联动 S客厅"),
                CalcRow::group(0, Specialty::Rebar, "钢筋工程"),
                CalcRow::item(1, Specialty::Rebar, "G纵筋", "KL1 上部通长筋", "(6.0[净跨] + 1.4[两端锚固]) * Φ20 * 4[4根]", "1", "kg", "HRB400 Φ20，理论重2.466"),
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

pub fn evaluate_tree(doc: &ProjectDoc) -> Vec<EvalRowOutput> {
    let n = doc.rows.len();
    let mut outputs = Vec::with_capacity(n);
    let mut vars: HashMap<String, f64> = HashMap::new();
    for (k, v, _) in builtin_constants() {
        vars.insert(k.to_string(), v);
    }
    // 注入所有持久化的图纸量测变量（如 D01_M001），使计算表真正引用图纸来源！
    for m in &doc.measurements {
        vars.insert(m.id.clone(), m.raw_value);
    }

    let mut seq = 0usize;
    let mut level_counters = [0usize; 4];
    let mut collapsed_at: Option<u8> = None;

    let mut var_owner_row: HashMap<String, usize> = HashMap::new();
    for (idx, row) in doc.rows.iter().enumerate() {
        if row.kind == RowKind::Item {
            let vn = row.var_name.trim();
            if !vn.is_empty() { var_owner_row.insert(vn.to_string(), idx); }
        }
    }

    for (idx, row) in doc.rows.iter().enumerate() {
        let visible = if let Some(cl) = collapsed_at {
            if row.level > cl { false } else { collapsed_at = None; true }
        } else { true };
        if visible && row.kind == RowKind::Group && row.collapsed { collapsed_at = Some(row.level); }

        let lvl = (row.level as usize).min(3);
        level_counters[lvl] += 1;
        for c in &mut level_counters[(lvl + 1)..] { *c = 0; }
        let code = level_counters[..=lvl].iter().map(|c| c.max(&1).to_string()).collect::<Vec<_>>().join(".");

        if row.kind == RowKind::Group {
            outputs.push(EvalRowOutput {
                visible, tree_code: code, seq_label: String::new(),
                expr_value: Ok(0.0), count_value: Ok(0.0), subtotal: Ok(0.0),
                group_totals: BTreeMap::new(), single_unit_sum: None,
            });
            continue;
        }

        seq += 1;
        let row_tag = format!("R{seq}");

        let expr_res = match formula::parse_formula(&row.formula) {
            Ok(Some(ast)) => {
                let mut refs = Vec::new();
                formula::collect_vars(&ast, &mut refs);
                let mut ref_err = None;
                let mut seen = HashSet::new();
                for r in refs {
                    if !seen.insert(r.clone()) { continue; }
                    if r.eq_ignore_ascii_case(&row_tag) || (!row.var_name.trim().is_empty() && r == row.var_name.trim()) {
                        ref_err = Some(format!("自引用 '{r}'"));
                        break;
                    }
                    if let Some(&owner_idx) = var_owner_row.get(&r) {
                        if owner_idx > idx {
                            ref_err = Some(format!("变量 '{r}' 定义在下方第 {} 行", owner_idx + 1));
                            break;
                        }
                    }
                }
                if let Some(err) = ref_err { Err(err) } else { formula::eval_expr(&ast, &vars).map(|v| round_n(v, doc.expr_decimals)) }
            }
            Ok(None) => Ok(0.0),
            Err(e) => Err(e),
        };

        let count_res = if row.count_expr.trim().is_empty() { Ok(1.0) }
        else { match formula::parse_formula(&row.count_expr) { Ok(Some(ast)) => formula::eval_expr(&ast, &vars), Ok(None) => Ok(1.0), Err(e) => Err(e) } };

        let subtotal = match (&expr_res, &count_res) {
            (Ok(ev), Ok(cv)) => Ok(round_n(ev * cv, doc.total_decimals)),
            (Err(e), _) => Err(e.clone()),
            (_, Err(e)) => Err(format!("系数错误: {e}")),
        };

        if let Ok(sub_val) = subtotal {
            vars.insert(row_tag.clone(), sub_val);
            let vn = row.var_name.trim();
            if !vn.is_empty() { vars.insert(vn.to_string(), sub_val); }
        }

        outputs.push(EvalRowOutput {
            visible, tree_code: code, seq_label: row_tag,
            expr_value: expr_res, count_value: count_res, subtotal,
            group_totals: BTreeMap::new(), single_unit_sum: None,
        });
    }

    for g_idx in 0..n {
        if doc.rows[g_idx].kind != RowKind::Group { continue; }
        let g_lvl = doc.rows[g_idx].level;
        let mut sums: BTreeMap<String, f64> = BTreeMap::new();
        for j in (g_idx + 1)..n {
            if doc.rows[j].level <= g_lvl { break; }
            if doc.rows[j].kind == RowKind::Item {
                if let Ok(val) = outputs[j].subtotal {
                    let u = if doc.rows[j].unit.trim().is_empty() { "无单位".to_string() } else { doc.rows[j].unit.trim().to_string() };
                    *sums.entry(u).or_insert(0.0) += val;
                }
            }
        }
        if sums.len() == 1 {
            if let Some((u, v)) = sums.iter().next() { outputs[g_idx].single_unit_sum = Some((*v, u.clone())); }
        }
        outputs[g_idx].group_totals = sums;
    }
    outputs
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::templates::{builtin_template_metas, CustomTemplate, TemplateField, WizardKind};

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
        assert_eq!(doc.rows[1].review_status, ReviewStatus::ManualOverride, "manual_override 应提升状态");
        assert!(!doc.rows[1].locked);
        assert!(doc.mappings.is_empty() && doc.custom_templates.is_empty());
        assert_eq!(doc.drawings[0].building, "");
        assert_eq!(doc.drawings[0].meta_label(), "一层平面");
    }

    #[test]
    fn new_fields_roundtrip() {
        let mut doc = ProjectDoc::default();
        doc.rows[2].review_status = ReviewStatus::Verified;
        doc.rows[2].locked = true;
        doc.mappings.push(MappingRule {
            id: "M1".into(), layer_pattern: "WALL*".into(), block_name: String::new(),
            component: "墙".into(), specialty: Specialty::Civil, item_name: "砌体墙".into(),
            unit: "m³".into(), formula_template: "{value}*0.24[墙厚]".into(), note: String::new(),
        });
        doc.custom_templates.push(CustomTemplate {
            id: "T1".into(), name: "自定义板".into(), specialty: Specialty::Civil,
            scope: "矩形板".into(), assumptions: vec!["不扣洞".into()], version: "1.1".into(),
            unit: "m³".into(), formula_template: "{长}*{宽}*{厚}".into(),
            fields: vec![
                TemplateField { label: "长".into(), default_value: "6".into(), unit: "m".into() },
                TemplateField { label: "宽".into(), default_value: "4".into(), unit: "m".into() },
                TemplateField { label: "厚".into(), default_value: "0.12".into(), unit: "m".into() },
            ],
            note: String::new(),
        });
        doc.drawings.push(SavedCadDrawing {
            id: "D01".into(), name: "一层平面".into(), source_sha256: String::new(),
            unit_mm_to_m: true, payload_json: "{}".into(), building: "1#楼".into(),
            floor: "一层".into(), discipline: "建筑".into(), sheet_no: "建施-101".into(),
            revision: "A".into(),
        });
        let txt = serde_json::to_string(&doc).unwrap();
        let back = ProjectDoc::from_json_str(&txt).unwrap();
        assert_eq!(back.rows[2].review_status, ReviewStatus::Verified);
        assert!(back.rows[2].locked);
        assert_eq!(back.mappings[0].component, "墙");
        assert_eq!(back.custom_templates[0].version, "1.1");
        assert_eq!(back.drawings[0].sheet_no, "建施-101");
        assert_eq!(back.drawings[0].meta_label(), "1#楼 / 一层 / 建筑 / 建施-101 / A");
    }

    #[test]
    fn mapping_match_and_build_row() {
        let rule = MappingRule {
            layer_pattern: "wall-*".into(), component: "墙".into(),
            item_name: "砌体墙工程量".into(), unit: "m³".into(),
            formula_template: "{value}*0.24[墙厚]".into(), ..Default::default()
        };
        assert!(rule.matches("WALL-240", None));
        assert!(!rule.matches("COLUMN", None));
        let meas = MeasurementRecord {
            id: "D01_M001".into(), drawing_id: "D01".into(), layer: "WALL-240".into(),
            kind: MeasureKind::Area, raw_value: 30.0, unit: "m²".into(), label: "墙面".into(),
        };
        let row = rule.build_row(2, &meas);
        assert_eq!(row.formula, "D01_M001*0.24[墙厚]");
        assert_eq!(row.source_measurement_id.as_deref(), Some("D01_M001"));
        assert_eq!(row.review_status, ReviewStatus::Pending);
    }

    #[test]
    fn custom_template_and_wizard_metadata() {
        let t = CustomTemplate {
            name: "板".into(), unit: "m³".into(), formula_template: "{1}*{2}".into(),
            fields: vec![
                TemplateField { label: "长".into(), default_value: "6".into(), unit: String::new() },
                TemplateField { label: "宽".into(), default_value: "4".into(), unit: String::new() },
            ],
            ..Default::default()
        };
        t.validate().unwrap();
        let rows = t.build_rows(1, &["5".into(), String::new()]);
        assert_eq!(rows[0].formula, "5*4");
        assert_eq!(rows[0].review_status, ReviewStatus::FormulaOnly);
        assert_eq!(t.metadata().version, "1.0");

        let metas = builtin_template_metas();
        assert_eq!(metas.len(), 12);
        assert!(metas.iter().all(|m| !m.scope.is_empty() && !m.assumptions.is_empty() && m.version == "1.0"));
        let rows = WizardKind::BrickWall.build_rows(2, &["42".into(), "3".into(), "0.24".into(), "3".into(), "10".into()]);
        assert_eq!(rows[0].review_status, ReviewStatus::FormulaOnly);
    }
}

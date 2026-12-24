pub mod formula;
pub mod takeoff;
pub mod templates;

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub enum Specialty { Civil, Mep, Decoration, Rebar }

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

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum MeasureKind { Length, Area, Count }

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
#[derive(Debug, Clone, Serialize, Deserialize)]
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
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedCadDrawing {
    pub id: String,
    pub name: String,
    pub source_sha256: String,
    pub unit_mm_to_m: bool,
    pub payload_json: String, // 由 gcsp-cad 序列化的 CadDocument JSON，解耦依赖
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
    /// 自动生成行的稳定键与生成时内容指纹；两者用于判断用户是否改过
    #[serde(default)]
    pub gen_key: Option<String>,
    #[serde(default)]
    pub gen_hash: Option<String>,
}

fn default_count() -> String { "1".into() }
fn default_schema_ver() -> u32 { 2 }

impl CalcRow {
    pub fn group(level: u8, specialty: Specialty, name: impl Into<String>) -> Self {
        Self {
            kind: RowKind::Group, level: level.min(3), collapsed: false, specialty,
            var_name: String::new(), name: name.into(), formula: String::new(),
            count_expr: String::new(), unit: String::new(), note: String::new(),
            source_measurement_id: None, source_label: None, manual_override: false, gen_key: None, gen_hash: None,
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
            source_measurement_id: None, source_label: None, manual_override: false, gen_key: None, gen_hash: None,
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
            manual_override: false, gen_key: None, gen_hash: None,
        }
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
}

impl ProjectDoc {
    pub fn from_json_str(txt: &str) -> Result<Self, String> {
        let mut doc = serde_json::from_str::<ProjectDoc>(txt)
            .map_err(|e| format!("无法识别的工程文件格式: {e}"))?;
        if doc.schema_version < 2 {
            doc.schema_version = 2;
        }
        Ok(doc)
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
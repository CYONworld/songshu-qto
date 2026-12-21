pub mod formula;
pub mod templates;

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub enum Specialty {
    Civil,
    Mep,
    Decoration,
    Rebar,
}

impl Specialty {
    pub fn label(&self) -> &'static str {
        match self {
            Specialty::Civil => "土建",
            Specialty::Mep => "水电安装",
            Specialty::Decoration => "装修",
            Specialty::Rebar => "钢筋",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum RowKind {
    Group, // 树状分组/分部节点
    Item,  // 具体算量明细行
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CalcRow {
    pub kind: RowKind,
    pub level: u8,       // 0..=3 树状层级
    pub collapsed: bool, // 分组是否折叠
    pub specialty: Specialty,
    pub var_name: String,
    pub name: String,
    pub formula: String,
    pub count_expr: String,
    pub unit: String,
    pub note: String,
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
            formula: String::new(),
            count_expr: String::new(),
            unit: String::new(),
            note: String::new(),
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
            formula: formula.into(),
            count_expr: count_expr.into(),
            unit: unit.into(),
            note: note.into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectDoc {
    pub project_name: String,
    pub expr_decimals: u8,
    pub total_decimals: u8,
    pub rows: Vec<CalcRow>,
}

// 兼容 v0.2 多表存档格式
#[derive(Debug, Deserialize)]
struct V2Sheet {
    sheet_name: String,
    default_specialty: Specialty,
    rows: Vec<V2Row>,
}
#[derive(Debug, Deserialize)]
enum V2RowKind { Normal, Section, Note }
#[derive(Debug, Deserialize)]
struct V2Row {
    kind: V2RowKind,
    specialty: Specialty,
    var_name: String,
    name: String,
    formula: String,
    count_expr: String,
    unit: String,
    note: String,
}
#[derive(Debug, Deserialize)]
struct V2ProjectDoc {
    project_name: String,
    expr_decimals: u8,
    total_decimals: u8,
    sheets: Vec<V2Sheet>,
}

impl ProjectDoc {
    pub fn from_json_str(txt: &str) -> Result<Self, String> {
        if let Ok(doc) = serde_json::from_str::<ProjectDoc>(txt) {
            return Ok(doc);
        }
        if let Ok(v2) = serde_json::from_str::<V2ProjectDoc>(txt) {
            let mut rows = Vec::new();
            for sh in v2.sheets {
                rows.push(CalcRow::group(0, sh.default_specialty, sh.sheet_name));
                let mut cur_lvl = 1u8;
                for r in sh.rows {
                    match r.kind {
                        V2RowKind::Section => {
                            rows.push(CalcRow::group(1, r.specialty, r.name));
                            cur_lvl = 2;
                        }
                        V2RowKind::Note => {
                            rows.push(CalcRow::group(cur_lvl, r.specialty, r.name));
                        }
                        V2RowKind::Normal => {
                            rows.push(CalcRow::item(
                                cur_lvl, r.specialty, r.var_name, r.name,
                                r.formula, r.count_expr, r.unit, r.note,
                            ));
                        }
                    }
                }
            }
            return Ok(ProjectDoc {
                project_name: v2.project_name,
                expr_decimals: v2.expr_decimals,
                total_decimals: v2.total_decimals,
                rows,
            });
        }
        Err("无法识别的工程文件格式".into())
    }
}

impl Default for ProjectDoc {
    fn default() -> Self {
        Self {
            project_name: "示例住宅楼工程计算书".into(),
            expr_decimals: 4,
            total_decimals: 3,
            rows: vec![
                CalcRow::group(0, Specialty::Civil, "1#楼工程"),
                CalcRow::group(1, Specialty::Civil, "土建工程"),
                CalcRow::group(2, Specialty::Civil, "基础与主体结构"),
                CalcRow::item(
                    3, Specialty::Civil, "V独基", "独立基础混凝土",
                    "2.4*2.4*0.3[下阶] + PRISMOID(2.4,2.4,0.8,0.8,0.25)[上阶棱台]",
                    "6[6个基础]", "m³", "C30商砼",
                ),
                CalcRow::item(
                    3, Specialty::Civil, "", "一层外墙砌筑",
                    "(12.6+8.4)*2*3.0[毛墙面积] - 1.5*2.1[门] - 1.8*1.5*4[窗]",
                    "0.24[240墙厚]", "m³", "240砖墙",
                ),
                CalcRow::group(1, Specialty::Mep, "水电安装工程"),
                CalcRow::item(
                    2, Specialty::Mep, "", "给水管橡塑保温",
                    "PIPE_INSU(0.108[DN100外径], 0.030[厚30mm], 45.5[水平]+3.6*2[立管])",
                    "1", "m³", "1.033规范绝热系数",
                ),
                CalcRow::item(
                    2, Specialty::Mep, "", "照明穿线 BV-2.5",
                    "36.4[平面管长] + (3.2-1.3)*5[开关立管] + 0.5*2[配电箱预留]",
                    "3[3根线]", "m", "平面+立管+预留",
                ),
                CalcRow::group(1, Specialty::Decoration, "室内装修工程"),
                CalcRow::item(
                    2, Specialty::Decoration, "S客厅", "客厅地面面积",
                    "5.4*4.2[主客厅] + 1.2*2.4[过道]",
                    "1", "m²", "下方直接引用 S客厅",
                ),
                CalcRow::item(
                    2, Specialty::Decoration, "", "客厅水泥砂浆找平层",
                    "S客厅 * 0.03[30mm厚]",
                    "1.02[含2%损耗]", "m³", "自动联动 S客厅",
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
    pub group_totals: BTreeMap<String, f64>, // 仅 Group 使用：按单位汇总下属子项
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
    let mut seq = 0usize;
    let mut level_counters = [0usize; 4];
    let mut collapsed_at: Option<u8> = None;

    let mut var_owner_row: HashMap<String, usize> = HashMap::new();
    for (idx, row) in doc.rows.iter().enumerate() {
        if row.kind == RowKind::Item {
            let vn = row.var_name.trim();
            if !vn.is_empty() {
                var_owner_row.insert(vn.to_string(), idx);
            }
        }
    }

    for (idx, row) in doc.rows.iter().enumerate() {
        let visible = if let Some(cl) = collapsed_at {
            if row.level > cl {
                false
            } else {
                collapsed_at = None;
                true
            }
        } else {
            true
        };

        if visible && row.kind == RowKind::Group && row.collapsed {
            collapsed_at = Some(row.level);
        }

        if row.kind == RowKind::Group {
            let lvl = (row.level as usize).min(3);
            level_counters[lvl] += 1;
            for c in &mut level_counters[(lvl + 1)..] {
                *c = 0;
            }
            let code = level_counters[..=lvl]
                .iter()
                .map(|c| c.max(&1).to_string())
                .collect::<Vec<_>>()
                .join(".");

            outputs.push(EvalRowOutput {
                visible,
                tree_code: code,
                seq_label: String::new(),
                expr_value: Ok(0.0),
                count_value: Ok(0.0),
                subtotal: Ok(0.0),
                group_totals: BTreeMap::new(),
            });
            .map(|c| c.max(&1).to_string())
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
                    if r.eq_ignore_ascii_case(&row_tag)
                        || (!row.var_name.trim().is_empty() && r == row.var_name.trim())
                    {
                        ref_err = Some(format!("检测到自引用 '{r}'"));
                        break;
                    }
                    if let Some(&owner_idx) = var_owner_row.get(&r) {
                        if owner_idx > idx {
                            ref_err = Some(format!("变量 '{r}' 在下方第 {} 行，无法向前引用", owner_idx + 1));
                            break;
                        }
                    }
                }
                if let Some(err) = ref_err {
                    Err(err)
                } else {
                    formula::eval_expr(&ast, &vars).map(|v| round_n(v, doc.expr_decimals))
                }
            }
            Ok(None) => Ok(0.0),
            Err(e) => Err(e),
        };

        let count_res = if row.count_expr.trim().is_empty() {
            Ok(1.0)
        } else {
            match formula::parse_formula(&row.count_expr) {
                Ok(Some(ast)) => formula::eval_expr(&ast, &vars),
                Ok(None) => Ok(1.0),
                Err(e) => Err(e),
            }
        };

        let subtotal = match (&expr_res, &count_res) {
            (Ok(ev), Ok(cv)) => Ok(round_n(ev * cv, doc.total_decimals)),
            (Err(e), _) => Err(e.clone()),
            (_, Err(e)) => Err(format!("数量栏错误: {e}")),
        };

        if let Ok(sub_val) = subtotal {
            vars.insert(row_tag.clone(), sub_val);
            let vn = row.var_name.trim();
            if !vn.is_empty() {
                vars.insert(vn.to_string(), sub_val);
            }
        }

        outputs.push(EvalRowOutput {
            visible,
            tree_code: String::new(),
            seq_label: row_tag,
            expr_value: expr_res,
            count_value: count_res,
            subtotal,
            group_totals: BTreeMap::new(),
        });
    }

    // 汇总每个 Group 分组行下属子孙 Item 的工程量
    for g_idx in 0..n {
        if doc.rows[g_idx].kind != RowKind::Group {
            continue;
        }
        let g_lvl = doc.rows[g_idx].level;
        let mut sums: BTreeMap<String, f64> = BTreeMap::new();
        for j in (g_idx + 1)..n {
            if doc.rows[j].level <= g_lvl {
                break;
            }
            if doc.rows[j].kind == RowKind::Item {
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
        outputs[g_idx].group_totals = sums;
    }

    outputs
}

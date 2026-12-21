pub mod formula;
pub mod templates;

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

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

    pub fn all() -> [Specialty; 4] {
        [Specialty::Civil, Specialty::Mep, Specialty::Decoration, Specialty::Rebar]
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum RowKind {
    Normal,
    Section,
    Note,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CalcRow {
    pub kind: RowKind,
    pub specialty: Specialty,
    pub var_name: String,
    pub name: String,
    pub formula: String,
    pub count_expr: String,
    pub unit: String,
    pub note: String,
}

impl CalcRow {
    pub fn new_normal(specialty: Specialty, name: impl Into<String>, unit: impl Into<String>) -> Self {
        Self {
            kind: RowKind::Normal,
            specialty,
            var_name: String::new(),
            name: name.into(),
            formula: String::new(),
            count_expr: "1".into(),
            unit: unit.into(),
            note: String::new(),
        }
    }

    pub fn new_section(specialty: Specialty, title: impl Into<String>) -> Self {
        Self {
            kind: RowKind::Section,
            specialty,
            var_name: String::new(),
            name: title.into(),
            formula: String::new(),
            count_expr: String::new(),
            unit: String::new(),
            note: String::new(),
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

impl Default for ProjectDoc {
    fn default() -> Self {
        Self {
            project_name: "新建工程计算书".into(),
            expr_decimals: 4,
            total_decimals: 3,
            rows: vec![
                CalcRow::new_section(Specialty::Civil, "一、土建基础及主体工程"),
                CalcRow {
                    kind: RowKind::Normal,
                    specialty: Specialty::Civil,
                    var_name: "V独基".into(),
                    name: "独立基础混凝土".into(),
                    formula: "2.4*2.4*0.3[下阶] + PRISMOID(2.4, 2.4, 0.8, 0.8, 0.25)[上阶棱台]".into(),
                    count_expr: "6[6个基础]".into(),
                    unit: "m³".into(),
                    note: "C30商砼".into(),
                },
                CalcRow::new_section(Specialty::Decoration, "二、室内装饰装修工程"),
                CalcRow {
                    kind: RowKind::Normal,
                    specialty: Specialty::Decoration,
                    var_name: "S客厅".into(),
                    name: "客厅地面面积".into(),
                    formula: "5.4*4.2[主客厅] + 1.2*2.4[过道]".into(),
                    count_expr: "1".into(),
                    unit: "m²".into(),
                    note: "供后续行引用 S客厅".into(),
                },
                CalcRow {
                    kind: RowKind::Normal,
                    specialty: Specialty::Decoration,
                    var_name: String::new(),
                    name: "客厅水泥砂浆找平层".into(),
                    formula: "S客厅 * 0.03[30mm厚]".into(),
                    count_expr: "1.02[含2%损耗]".into(),
                    unit: "m³".into(),
                    note: "自动联动 S客厅".into(),
                },
                CalcRow::new_section(Specialty::Mep, "三、水电安装工程"),
                CalcRow {
                    kind: RowKind::Normal,
                    specialty: Specialty::Mep,
                    var_name: String::new(),
                    name: "给水管橡塑保温".into(),
                    formula: "PIPE_INSU(0.108[DN100外径], 0.030[厚30mm], 45.5[水平]+3.6*2[立管])".into(),
                    count_expr: "1".into(),
                    unit: "m³".into(),
                    note: "1.033规范绝热系数".into(),
                },
            ],
        }
    }
}

#[derive(Debug, Clone)]
pub struct EvalRowOutput {
    pub seq_label: String,
    pub expr_value: Result<f64, String>,
    pub count_value: Result<f64, String>,
    pub subtotal: Result<f64, String>,
}

pub fn round_n(v: f64, decimals: u8) -> f64 {
    let f = 10f64.powi(decimals as i32);
    let r = (v * f).round() / f;
    if r == -0.0 { 0.0 } else { r }
}

pub fn evaluate_project(doc: &ProjectDoc) -> Vec<EvalRowOutput> {
    let mut outputs = Vec::with_capacity(doc.rows.len());
    let mut vars: HashMap<String, f64> = HashMap::new();
    let mut seq = 0usize;

    let mut var_owner_row: HashMap<String, usize> = HashMap::new();
    for (idx, row) in doc.rows.iter().enumerate() {
        let vn = row.var_name.trim();
        if !vn.is_empty() {
            var_owner_row.insert(vn.to_string(), idx);
        }
    }

    for (idx, row) in doc.rows.iter().enumerate() {
        if row.kind != RowKind::Normal {
            outputs.push(EvalRowOutput {
                seq_label: if row.kind == RowKind::Section { "§".into() } else { "-".into() },
                expr_value: Ok(0.0),
                count_value: Ok(0.0),
                subtotal: Ok(0.0),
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
                    if r.eq_ignore_ascii_case(&row_tag)
                        || (!row.var_name.trim().is_empty() && r == row.var_name.trim())
                    {
                        ref_err = Some(format!("检测到自引用 '{r}'"));
                        break;
                    }
                    if let Some(&owner_idx) = var_owner_row.get(&r) {
                        if owner_idx > idx {
                            ref_err = Some(format!("变量 '{r}' 定义在下方第 {} 行，无法向前引用", owner_idx + 1));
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
            seq_label: seq.to_string(),
            expr_value: expr_res,
            count_value: count_res,
            subtotal,
        });
    }

    outputs
}
//! 工程级参数表（beta.5）：层高 / 墙厚 / 保温系数等全局参数变量。
//!
//! 参数以 `name` 作为公式变量名被任意计算行引用（如 `墙长*层高*墙厚`），
//! 求值时由 [`crate::evaluate_tree`] 注入变量表，改一处参数全工程联动。
//! 持久化在 `ProjectDoc.parameters`，旧 .gcsp 无此字段时默认空表（serde 兼容）。

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// 一条工程参数。`name` 即公式中引用的变量名（如 "层高" / "墙厚" / "保温系数"），
/// 须为合法公式标识符：首字符为字母/下划线/中文，其余为字母/数字/下划线/中文。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProjectParameter {
    /// 公式变量名（唯一），如 "层高"
    pub name: String,
    /// 参数值（有限数）
    #[serde(default)]
    pub value: f64,
    /// 单位，如 "m"；系数类可为空或 "-"
    #[serde(default)]
    pub unit: String,
    /// 说明，如 "标准层层高，墙面/墙体公式引用"
    #[serde(default)]
    pub note: String,
    /// 分组，如 "建筑" / "装修" / "安装"，界面分组展示用，可空
    #[serde(default)]
    pub group: String,
}

impl Default for ProjectParameter {
    fn default() -> Self {
        Self {
            name: String::new(),
            value: 0.0,
            unit: String::new(),
            note: String::new(),
            group: String::new(),
        }
    }
}

impl ProjectParameter {
    pub fn new(name: impl Into<String>, value: f64, unit: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            value,
            unit: unit.into(),
            note: String::new(),
            group: String::new(),
        }
    }

    pub fn with_note(mut self, note: impl Into<String>) -> Self {
        self.note = note.into();
        self
    }

    pub fn with_group(mut self, group: impl Into<String>) -> Self {
        self.group = group.into();
        self
    }

    /// 校验单条参数：变量名合法、值有限。
    pub fn validate(&self) -> Result<(), String> {
        validate_parameter_name(&self.name)?;
        if !self.value.is_finite() {
            return Err(format!(
                "参数「{}」的值必须为有限数，收到 {}",
                self.name.trim(),
                self.value
            ));
        }
        Ok(())
    }
}

/// 公式函数名/保留名，参数名不得与之冲突（否则公式解析歧义）。
const RESERVED_NAMES: &[&str] = &[
    "PI",
    "SQRT",
    "ABS",
    "INT",
    "ROUND",
    "ROUNDUP",
    "ROUNDDOWN",
    "POWER",
    "MOD",
    "MAX",
    "MIN",
    "SUM",
    "IF",
    "SIN",
    "COS",
    "TAN",
    "SIND",
    "COSD",
    "TAND",
    "TRAPEZOID",
    "PRISMOID",
    "CIRCLE_S",
    "CIRCLE_C",
    "REBAR_W",
    "PIPE_INSU",
];

/// 参数名是否为合法公式标识符（与 formula 分词规则一致）且非保留名/行号名。
pub fn validate_parameter_name(name: &str) -> Result<(), String> {
    let n = name.trim();
    if n.is_empty() {
        return Err("参数名不能为空".into());
    }
    let mut chars = n.chars();
    let first = chars.next().unwrap();
    // 与 formula::is_ident_start 一致：字母 / 下划线 / 非 ASCII 非标点（中文等）
    let first_ok =
        first.is_alphabetic() || first == '_' || (!first.is_ascii() && !is_formula_punct(first));
    if !first_ok {
        return Err(format!("参数名「{n}」首字符必须是字母、下划线或中文"));
    }
    for c in chars {
        let ok = c.is_alphanumeric() || c == '_' || (!c.is_ascii() && !is_formula_punct(c));
        if !ok {
            return Err(format!("参数名「{n}」含非法字符 '{c}'，公式中无法引用"));
        }
    }
    if RESERVED_NAMES.iter().any(|r| r.eq_ignore_ascii_case(n)) {
        return Err(format!("参数名「{n}」与公式函数/保留名冲突"));
    }
    // R<数字> 是行号引用保留名
    if n.len() > 1
        && (n.starts_with('R') || n.starts_with('r'))
        && n[1..].chars().all(|c| c.is_ascii_digit())
    {
        return Err(format!("参数名「{n}」与行号引用（R1/R2…）冲突"));
    }
    Ok(())
}

fn is_formula_punct(c: char) -> bool {
    matches!(
        c,
        '+' | '-'
            | '*'
            | '/'
            | '^'
            | '%'
            | '('
            | ')'
            | ','
            | '<'
            | '>'
            | '='
            | '!'
            | '.'
            | '['
            | ']'
            | '【'
            | '】'
            | '{'
            | '}'
            | '（'
            | '）'
            | '×'
            | '÷'
            | '＋'
            | '－'
            | '，'
            | '．'
    )
}

/// 校验整张参数表：逐条合法 + 变量名不重复。返回全部问题（空 = 通过）。
pub fn validate_parameters(params: &[ProjectParameter]) -> Vec<String> {
    let mut problems = Vec::new();
    let mut seen: HashMap<String, usize> = HashMap::new();
    for (i, p) in params.iter().enumerate() {
        if let Err(e) = p.validate() {
            problems.push(format!("第{}条参数: {e}", i + 1));
        }
        let key = p.name.trim().to_string();
        if !key.is_empty() {
            if let Some(&first) = seen.get(&key) {
                problems.push(format!(
                    "参数名「{key}」重复（第{}条与第{}条），公式引用不确定",
                    first + 1,
                    i + 1
                ));
            } else {
                seen.insert(key, i);
            }
        }
    }
    problems
}

/// 参数表 -> 公式变量表（重名时后者覆盖，与求值注入顺序一致；非法/非有限值跳过）。
pub fn parameter_vars(params: &[ProjectParameter]) -> HashMap<String, f64> {
    let mut vars = HashMap::new();
    for p in params {
        let name = p.name.trim();
        if !name.is_empty() && p.value.is_finite() {
            vars.insert(name.to_string(), p.value);
        }
    }
    vars
}

/// 新建工程的默认参数表（常用值，用户可改）。旧工程加载时不自动填充，
/// 需要时调用 `ProjectDoc::ensure_default_parameters`。
pub fn default_parameters() -> Vec<ProjectParameter> {
    vec![
        ProjectParameter::new("层高", 3.0, "m")
            .with_group("建筑")
            .with_note("标准层层高，墙体/墙面公式引用"),
        ProjectParameter::new("墙厚", 0.24, "m")
            .with_group("建筑")
            .with_note("默认墙厚（240墙），外墙/内墙不同时另设参数"),
        ProjectParameter::new("外墙厚", 0.24, "m").with_group("建筑"),
        ProjectParameter::new("内墙厚", 0.12, "m").with_group("建筑"),
        ProjectParameter::new("板厚", 0.12, "m").with_group("结构"),
        ProjectParameter::new("保温系数", 1.033, "-")
            .with_group("安装")
            .with_note("绝热工程量规范系数（PIPE_INSU 已内置，手工公式可引用）"),
        ProjectParameter::new("保温厚", 0.03, "m")
            .with_group("安装")
            .with_note("保温层厚度"),
        ProjectParameter::new("门高", 2.1, "m")
            .with_group("建筑")
            .with_note("门占位高度，平面识别无高度时推导门规格（宽×门高），请按门窗表改"),
        ProjectParameter::new("窗高", 1.5, "m")
            .with_group("建筑")
            .with_note("窗占位高度，平面识别无高度时推导窗规格（宽×窗高），请按门窗表改"),
        ProjectParameter::new("梁宽", 0.25, "m")
            .with_group("结构")
            .with_note("梁截面宽占位，梁混凝土体积公式引用，请按梁截面改"),
        ProjectParameter::new("梁高", 0.6, "m")
            .with_group("结构")
            .with_note("梁截面高占位，梁混凝土体积公式引用，请按梁截面改"),
        ProjectParameter::new("踢脚高", 0.1, "m")
            .with_group("装修")
            .with_note("踢脚线高度，房间联动公式引用"),
        ProjectParameter::new("损耗率", 0.02, "-")
            .with_group("通用")
            .with_note("材料损耗率，如公式 *(1+损耗率)"),
    ]
}

/// 常量表导出 CSV（beta.9 左栏底部「导出常量」）：内置常量
/// （钢筋 Φ 理论重量等）+ 工程参数（用户常量）一表，
/// 列：常量名,值,单位,来源,说明。含逗号/引号/换行的字段
/// 按 CSV 规则加引号转义；Excel 打开中文需 UTF-8 BOM，
/// 由调用方写文件时加，本函数只产文本。
pub fn constants_csv(builtin: &[(&str, f64, &str)], params: &[ProjectParameter]) -> String {
    fn esc(field: &str) -> String {
        if field.contains([',', '"', '\n', '\r']) {
            format!("\"{}\"", field.replace('"', "\"\""))
        } else {
            field.to_string()
        }
    }
    let mut out = String::from("常量名,值,单位,来源,说明\n");
    for (name, value, unit) in builtin {
        out.push_str(&format!(
            "{},{},{},内置常量,\n",
            esc(name),
            value,
            esc(unit)
        ));
    }
    for p in params {
        out.push_str(&format!(
            "{},{},{},工程参数,{}\n",
            esc(p.name.trim()),
            p.value,
            esc(p.unit.trim()),
            esc(p.note.trim())
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_parameters_valid_and_unique() {
        let params = default_parameters();
        assert!(validate_parameters(&params).is_empty());
        let vars = parameter_vars(&params);
        assert_eq!(vars["层高"], 3.0);
        assert_eq!(vars["墙厚"], 0.24);
        assert_eq!(vars["保温系数"], 1.033);
    }

    #[test]
    fn parameter_name_validation() {
        assert!(validate_parameter_name("层高").is_ok());
        assert!(validate_parameter_name("H_层高2").is_ok());
        assert!(validate_parameter_name("").is_err());
        assert!(validate_parameter_name("2层高").is_err());
        assert!(validate_parameter_name("层 高").is_err());
        assert!(validate_parameter_name("层高*2").is_err());
        assert!(validate_parameter_name("SUM").is_err());
        assert!(validate_parameter_name("R12").is_err());
        assert!(validate_parameter_name("Φ20").is_ok()); // 与内置常量同名由 check 层拦截
    }

    #[test]
    fn validate_parameters_reports_duplicates_and_bad_values() {
        let params = vec![
            ProjectParameter::new("层高", 3.0, "m"),
            ProjectParameter::new("层高", 3.3, "m"),
            ProjectParameter::new("墙厚", f64::NAN, "m"),
        ];
        let problems = validate_parameters(&params);
        assert_eq!(problems.len(), 2, "{problems:?}");
        // 非有限值不注入变量表
        let vars = parameter_vars(&params);
        assert!(!vars.contains_key("墙厚"));
        assert_eq!(vars["层高"], 3.3);
    }
    #[test]
    fn constants_csv_builtin_and_params_escaped() {
        let csv = constants_csv(
            &[("Φ20", 2.466, "kg/m")],
            &[
                ProjectParameter::new("层高", 3.0, "m").with_note("标准层,含梁"),
                ProjectParameter::new("系数", 1.033, "-"),
            ],
        );
        let lines: Vec<&str> = csv.lines().collect();
        assert_eq!(lines[0], "常量名,值,单位,来源,说明");
        assert_eq!(lines[1], "Φ20,2.466,kg/m,内置常量,");
        assert_eq!(lines[2], "层高,3,m,工程参数,\"标准层,含梁\"");
        assert_eq!(lines[3], "系数,1.033,-,工程参数,");
    }
}

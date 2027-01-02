//! 公式/工程检查：`check_project(doc) -> Vec<Issue>`。
//! 覆盖语法错误、循环引用、空引用、未知变量、引用代码重复、
//! 单位冲突（明显不一致时）、负数异常，以及求值错误/前向引用。
//! beta.8 多计算表：引用代码重复/R 标签/量纲/引用图均按表独立
//! （同名 var 不同表不冲突，同表重复报错）；跨表引用不报未知
//! 变量、不建引用边，由 evaluate_tree 的跨表错误经 EvalError 呈现。

use crate::formula::{BinOp, Expr, collect_vars, parse_formula};
use crate::{
    ProjectDoc, RowKind, builtin_constants, evaluate_tree, normalize_unit, settlement_unit_for,
    validate_parameters,
};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IssueSeverity {
    Error,
    Warning,
}

impl IssueSeverity {
    pub fn label(&self) -> &'static str {
        match self {
            IssueSeverity::Error => "错误",
            IssueSeverity::Warning => "警告",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IssueKind {
    /// 公式/系数语法错误
    SyntaxError,
    /// 循环引用（含自引用）
    CircularReference,
    /// 空引用：来源量测 id 不存在
    EmptyReference,
    /// 明细行公式为空
    EmptyFormula,
    /// 未知变量/行号
    UnknownVariable,
    /// 引用代码（var_name / 量测 id）重复或与保留名冲突
    DuplicateVarName,
    /// 单位冲突：相加减的量纲不一致，或纯引用结果量纲与本行单位明显不一致
    UnitConflict,
    /// 负数异常：工程量/系数/量测值为负
    NegativeValue,
    /// 引用了下方才定义的行（当前求值顺序不支持）
    ForwardReference,
    /// 其它求值错误（除零、未知函数等）
    EvalError,
}

impl IssueKind {
    pub fn label(&self) -> &'static str {
        match self {
            IssueKind::SyntaxError => "语法错误",
            IssueKind::CircularReference => "循环引用",
            IssueKind::EmptyReference => "空引用",
            IssueKind::EmptyFormula => "公式为空",
            IssueKind::UnknownVariable => "未知变量",
            IssueKind::DuplicateVarName => "引用代码重复",
            IssueKind::UnitConflict => "单位冲突",
            IssueKind::NegativeValue => "负数异常",
            IssueKind::ForwardReference => "前向引用",
            IssueKind::EvalError => "求值错误",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Issue {
    pub severity: IssueSeverity,
    pub kind: IssueKind,
    /// doc.rows 中的 0-based 下标；与具体行无关（如量测重复）时为 None
    pub row_index: Option<usize>,
    /// 相关引用代码（var_name / 变量名），无则为空
    pub var_name: String,
    pub message: String,
}

impl Issue {
    fn new(
        severity: IssueSeverity,
        kind: IssueKind,
        row_index: Option<usize>,
        var_name: impl Into<String>,
        message: String,
    ) -> Self {
        Self {
            severity,
            kind,
            row_index,
            var_name: var_name.into(),
            message,
        }
    }
    pub fn is_error(&self) -> bool {
        self.severity == IssueSeverity::Error
    }
}

// ---------- 量纲推断（长度, 质量, 计数） ----------
type Dim = [i32; 3];
const DIMLESS: Dim = [0, 0, 0];

fn base_dim(name: &str) -> Option<Dim> {
    match name {
        "m" | "mm" | "cm" | "km" | "米" => Some([1, 0, 0]),
        "kg" | "t" | "g" | "吨" => Some([0, 1, 0]),
        "个" | "樘" | "套" | "根" | "处" | "台" | "项" | "块" | "组" | "件" | "眼" | "孔"
        | "座" | "扇" | "盏" | "榀" | "片" | "张" | "条" | "道" | "间" => Some([0, 0, 1]),
        _ => None,
    }
}

/// 解析单位字符串为量纲；无法识别返回 None（不参与单位检查，避免误报）。
pub fn unit_dim(unit: &str) -> Option<Dim> {
    let u = unit
        .trim()
        .replace('㎡', "m²")
        .replace('㎥', "m³")
        .replace("m2", "m²")
        .replace("m3", "m³");
    if u.is_empty() || u == "-" || u == "无单位" {
        return None;
    }
    let mut dim = DIMLESS;
    let mut parts = u.split('/');
    let numer = parts.next()?;
    let denom = parts.next();
    if parts.next().is_some() {
        return None;
    }
    let apply = |dim: &mut Dim, side: &str, sign: i32| -> Option<()> {
        for factor in side.split(['*', '·', '×']) {
            let f = factor.trim();
            if f.is_empty() {
                return None;
            }
            let (base, exp) = if let Some(b) = f.strip_suffix('²') {
                (b, 2)
            } else if let Some(b) = f.strip_suffix('³') {
                (b, 3)
            } else if let Some((b, e)) = f.split_once('^') {
                (b, e.parse::<i32>().ok()?)
            } else {
                (f, 1)
            };
            let bd = base_dim(base.trim())?;
            for i in 0..3 {
                dim[i] += sign * exp * bd[i];
            }
        }
        Some(())
    };
    apply(&mut dim, numer, 1)?;
    if let Some(d) = denom {
        apply(&mut dim, d, -1)?;
    }
    Some(dim)
}

fn dim_label(d: Dim) -> String {
    let names = ["m", "kg", "个"];
    let mut num: Vec<String> = Vec::new();
    let mut den: Vec<String> = Vec::new();
    for (i, &e) in d.iter().enumerate() {
        if e == 0 {
            continue;
        }
        let part = match e.abs() {
            1 => names[i].to_string(),
            2 => format!("{}²", names[i]),
            3 => format!("{}³", names[i]),
            n => format!("{}^{n}", names[i]),
        };
        if e > 0 {
            num.push(part)
        } else {
            den.push(part)
        }
    }
    if num.is_empty() && den.is_empty() {
        return "无量纲".into();
    }
    let n = if num.is_empty() {
        "1".to_string()
    } else {
        num.join("·")
    };
    if den.is_empty() {
        n
    } else {
        format!("{n}/{}", den.join("·"))
    }
}

/// 推断表达式量纲；相加减量纲明显不一致时把说明 push 到 `conflicts`。
/// 裸数字视为无量纲（可携带隐含单位），因此 `面积 * 0.03[厚]` 不误报。
fn infer_dim(
    expr: &Expr,
    var_dims: &HashMap<String, Option<Dim>>,
    conflicts: &mut Vec<String>,
) -> Option<Dim> {
    match expr {
        Expr::Number(_) => Some(DIMLESS),
        Expr::Var(name) => {
            if name.eq_ignore_ascii_case("PI") {
                return Some(DIMLESS);
            }
            var_dims
                .get(name)
                .copied()
                .flatten()
                .map(Some)
                .unwrap_or_else(|| var_dims.get(&name.to_ascii_uppercase()).copied().flatten())
        }
        Expr::UnaryMinus(e) | Expr::Percent(e) => infer_dim(e, var_dims, conflicts),
        Expr::Binary { op, left, right } => {
            let l = infer_dim(left, var_dims, conflicts);
            let r = infer_dim(right, var_dims, conflicts);
            match op {
                BinOp::Add | BinOp::Sub => match (l, r) {
                    (Some(a), Some(b)) => {
                        if a != DIMLESS && b != DIMLESS && a != b {
                            conflicts.push(format!(
                                "{} 与 {} 相{}，量纲不一致",
                                dim_label(a),
                                dim_label(b),
                                if *op == BinOp::Add { "加" } else { "减" }
                            ));
                            Some(a)
                        } else if a != DIMLESS {
                            Some(a)
                        } else {
                            Some(b)
                        }
                    }
                    (Some(a), None) => Some(a),
                    (None, Some(b)) => Some(b),
                    (None, None) => None,
                },
                BinOp::Mul => match (l, r) {
                    (Some(a), Some(b)) => Some([a[0] + b[0], a[1] + b[1], a[2] + b[2]]),
                    _ => None,
                },
                BinOp::Div => match (l, r) {
                    (Some(a), Some(b)) => Some([a[0] - b[0], a[1] - b[1], a[2] - b[2]]),
                    _ => None,
                },
                BinOp::Pow => match (l, &**right) {
                    (Some(a), Expr::Number(e)) if (*e - e.round()).abs() < 1e-9 => {
                        let n = e.round() as i32;
                        Some([a[0] * n, a[1] * n, a[2] * n])
                    }
                    (Some(a), _) if a == DIMLESS => Some(DIMLESS),
                    _ => None,
                },
                _ => Some(DIMLESS), // 比较运算
            }
        }
        Expr::Call { name, args } => {
            let uname = name.to_ascii_uppercase();
            let arg_dims: Vec<Option<Dim>> = args
                .iter()
                .map(|a| infer_dim(a, var_dims, conflicts))
                .collect();
            match uname.as_str() {
                "PI" | "SIN" | "COS" | "TAN" | "SIND" | "COSD" | "TAND" => Some(DIMLESS),
                "TRAPEZOID" => Some([2, 0, 0]),
                "PRISMOID" | "PIPE_INSU" => Some([3, 0, 0]),
                "CIRCLE_S" => Some([2, 0, 0]),
                "CIRCLE_C" => Some([1, 0, 0]),
                "REBAR_W" => Some([-1, 1, 0]),
                "SQRT" => match arg_dims.first().copied().flatten() {
                    Some(d) if d.iter().all(|e| e % 2 == 0) => Some([d[0] / 2, d[1] / 2, d[2] / 2]),
                    Some(d) if d == DIMLESS => Some(DIMLESS),
                    _ => None,
                },
                "ABS" | "INT" | "ROUND" | "ROUNDUP" | "ROUNDDOWN" => {
                    arg_dims.first().copied().flatten()
                }
                "MAX" | "MIN" | "SUM" => {
                    let known: Vec<Dim> = arg_dims
                        .iter()
                        .flatten()
                        .copied()
                        .filter(|d| *d != DIMLESS)
                        .collect();
                    if known.len() > 1 && known.iter().any(|d| *d != known[0]) {
                        conflicts.push(format!(
                            "{uname} 参数量纲不一致: {}",
                            known
                                .iter()
                                .map(|d| dim_label(*d))
                                .collect::<Vec<_>>()
                                .join(" / ")
                        ));
                    }
                    known.first().copied().or(Some(DIMLESS))
                }
                "IF" => {
                    let a = arg_dims.get(1).copied().flatten();
                    let b = arg_dims.get(2).copied().flatten();
                    if let (Some(x), Some(y)) = (a, b) {
                        if x != DIMLESS && y != DIMLESS && x != y {
                            conflicts.push(format!(
                                "IF 两分支量纲不一致: {} 与 {}",
                                dim_label(x),
                                dim_label(y)
                            ));
                        }
                    }
                    a.or(b)
                }
                _ => None,
            }
        }
    }
}

/// 公式中是否存在非 0/1 的裸数字（可能携带隐含单位，如厚度 0.24）。
/// 存在时不做「结果量纲 vs 本行单位」的终检，只保留加减内部冲突检查，避免误报。
fn has_bare_number(expr: &Expr) -> bool {
    match expr {
        Expr::Number(v) => v.abs() > 1e-12 && (v.abs() - 1.0).abs() > 1e-12,
        Expr::Var(_) => false,
        Expr::UnaryMinus(e) | Expr::Percent(e) => has_bare_number(e),
        Expr::Binary { left, right, .. } => has_bare_number(left) || has_bare_number(right),
        Expr::Call { args, .. } => args.iter().any(has_bare_number),
    }
}

fn row_display(doc: &ProjectDoc, idx: usize) -> String {
    let row = &doc.rows[idx];
    if row.var_name.trim().is_empty() {
        format!("第{}行「{}」", idx + 1, row.name)
    } else {
        format!("第{}行「{}」({})", idx + 1, row.name, row.var_name.trim())
    }
}

/// 全工程检查。返回按行序排列的问题列表（无行号的问题排最后）。
pub fn check_project(doc: &ProjectDoc) -> Vec<Issue> {
    let mut issues: Vec<Issue> = Vec::new();

    // ---- 变量注册表（按表独立）：(表, 引用代码) -> 行下标；
    // (表, R 序号) -> 行下标；另记 var_name 定义在哪些表（跨表判定） ----
    let sheet_ids = doc.effective_sheet_ids();
    let mut var_owner: HashMap<(String, String), usize> = HashMap::new();
    let mut var_sheets: HashMap<String, Vec<String>> = HashMap::new();
    let mut rtag_owner: HashMap<(String, String), usize> = HashMap::new();
    let mut seq_by_sheet: HashMap<String, usize> = HashMap::new();
    for (idx, row) in doc.rows.iter().enumerate() {
        if row.kind != RowKind::Item {
            continue;
        }
        let seq = seq_by_sheet.entry(sheet_ids[idx].clone()).or_insert(0);
        *seq += 1;
        rtag_owner.insert((sheet_ids[idx].clone(), format!("R{seq}")), idx);
        let vn = row.var_name.trim();
        if !vn.is_empty() {
            let sheets_of_var = var_sheets.entry(vn.to_string()).or_default();
            if !sheets_of_var.contains(&sheet_ids[idx]) {
                sheets_of_var.push(sheet_ids[idx].clone());
            }
            if let Some(&first) = var_owner.get(&(sheet_ids[idx].clone(), vn.to_string())) {
                issues.push(Issue::new(
                    IssueSeverity::Error,
                    IssueKind::DuplicateVarName,
                    Some(idx),
                    vn,
                    format!(
                        "引用代码 '{vn}' 重复：{} 与 {} 同名，后者会覆盖前者",
                        row_display(doc, first),
                        row_display(doc, idx)
                    ),
                ));
            } else {
                var_owner.insert((sheet_ids[idx].clone(), vn.to_string()), idx);
            }
        }
    }

    let builtin_names: HashSet<String> = builtin_constants()
        .iter()
        .map(|(k, _, _)| k.to_string())
        .collect();
    let mut meas_ids: HashSet<String> = HashSet::new();
    for m in &doc.measurements {
        if !meas_ids.insert(m.id.clone()) {
            issues.push(Issue::new(
                IssueSeverity::Error,
                IssueKind::DuplicateVarName,
                None,
                m.id.clone(),
                format!("量测 id '{}' 重复（{}），公式引用将不确定", m.id, m.label),
            ));
        }
        if m.raw_value < -1e-9 {
            issues.push(Issue::new(
                IssueSeverity::Warning,
                IssueKind::NegativeValue,
                None,
                m.id.clone(),
                format!("量测 '{}'({}) 数值为负: {}", m.id, m.label, m.raw_value),
            ));
        }
    }

    // ---- 工程参数表：校验 + 与内置常量/量测 id 冲突 ----
    for problem in validate_parameters(&doc.parameters) {
        issues.push(Issue::new(
            IssueSeverity::Error,
            IssueKind::DuplicateVarName,
            None,
            "",
            format!("工程参数表: {problem}"),
        ));
    }
    let mut param_names: HashSet<String> = HashSet::new();
    for param in &doc.parameters {
        let name = param.name.trim();
        if name.is_empty() {
            continue;
        }
        param_names.insert(name.to_string());
        if builtin_names.contains(name) || meas_ids.contains(name) {
            issues.push(Issue::new(
                IssueSeverity::Error,
                IssueKind::DuplicateVarName,
                None,
                name,
                format!("工程参数 '{name}' 与内置常量/量测 id 同名，公式引用将不确定"),
            ));
        }
        if param.value < -1e-9 {
            issues.push(Issue::new(
                IssueSeverity::Warning,
                IssueKind::NegativeValue,
                None,
                name,
                format!("工程参数 '{name}' 数值为负: {}", param.value),
            ));
        }
    }

    // 引用代码与保留名冲突
    for (idx, row) in doc.rows.iter().enumerate() {
        if row.kind != RowKind::Item {
            continue;
        }
        let vn = row.var_name.trim();
        if vn.is_empty() {
            continue;
        }
        let is_rtag = vn.len() > 1
            && (vn.starts_with('R') || vn.starts_with('r'))
            && vn[1..].chars().all(|c| c.is_ascii_digit());
        if meas_ids.contains(vn)
            || builtin_names.contains(vn)
            || param_names.contains(vn)
            || is_rtag
            || vn.eq_ignore_ascii_case("PI")
        {
            issues.push(Issue::new(
                IssueSeverity::Error,
                IssueKind::DuplicateVarName,
                Some(idx),
                vn,
                format!(
                    "{} 的引用代码 '{vn}' 与量测 id/内置常量/工程参数/行号保留名冲突",
                    row_display(doc, idx)
                ),
            ));
        }
    }

    // ---- 变量量纲表（按表独立）：基础量纲（内置/参数/量测）每表
    // 一份，行变量/R 标签只进本表，避免他表同名变量量纲串扰 ----
    let mut base_dims: HashMap<String, Option<Dim>> = HashMap::new();
    for (k, _, u) in builtin_constants() {
        base_dims.insert(k.to_string(), unit_dim(u));
    }
    for param in &doc.parameters {
        let name = param.name.trim();
        if !name.is_empty() {
            let dim = if param.unit.trim().is_empty() || param.unit.trim() == "-" {
                Some(DIMLESS)
            } else {
                unit_dim(&param.unit)
            };
            base_dims.insert(name.to_string(), dim);
        }
    }
    for m in &doc.measurements {
        base_dims.insert(m.id.clone(), unit_dim(&m.unit));
    }
    let mut var_dims_by_sheet: HashMap<String, HashMap<String, Option<Dim>>> = HashMap::new();
    for (idx, row) in doc.rows.iter().enumerate() {
        if row.kind != RowKind::Item {
            continue;
        }
        let d = unit_dim(&row.unit);
        let dims = var_dims_by_sheet
            .entry(sheet_ids[idx].clone())
            .or_insert_with(|| base_dims.clone());
        if let Some(((_, tag), _)) = rtag_owner.iter().find(|&(_, &i)| i == idx) {
            dims.insert(tag.clone(), d);
        }
        let vn = row.var_name.trim();
        if !vn.is_empty() {
            dims.entry(vn.to_string()).or_insert(d);
        }
    }

    // ---- 逐行：语法 / 空引用 / 未知变量 / 单位；同时建引用图 ----
    let mut edges: HashMap<usize, Vec<usize>> = HashMap::new();
    for (idx, row) in doc.rows.iter().enumerate() {
        if row.kind != RowKind::Item {
            continue;
        }
        if let Some(mid) = &row.source_measurement_id {
            if !mid.trim().is_empty() && !meas_ids.contains(mid.trim()) {
                issues.push(Issue::new(
                    IssueSeverity::Error,
                    IssueKind::EmptyReference,
                    Some(idx),
                    mid.clone(),
                    format!(
                        "{} 的来源量测 '{mid}' 不存在（可能已被重导删除）",
                        row_display(doc, idx)
                    ),
                ));
            }
        }

        // 结算单位口径：墙/柱/梁 m³、门窗樘、抹灰/模板/地面/墙面 m²
        if let Some(expected) = settlement_unit_for("", &row.name) {
            if !row.unit.trim().is_empty() && normalize_unit(&row.unit) != expected {
                issues.push(Issue::new(
                    IssueSeverity::Warning,
                    IssueKind::UnitConflict,
                    Some(idx),
                    row.var_name.trim(),
                    format!(
                        "{} 单位为 {}，按结算口径应为 {expected}（墙/柱/梁按 m³、门窗按规格以樘、抹灰/模板/地面/墙面按 m²；洞口面积只作扣减）",
                        row_display(doc, idx),
                        row.unit.trim()
                    ),
                ));
            }
        }

        let mut row_edges: Vec<usize> = Vec::new();
        for (field, text) in [("公式", &row.formula), ("系数", &row.count_expr)] {
            if field == "公式" && text.trim().is_empty() {
                issues.push(Issue::new(
                    IssueSeverity::Warning,
                    IssueKind::EmptyFormula,
                    Some(idx),
                    row.var_name.trim(),
                    format!("{} 公式为空，工程量按 0 计", row_display(doc, idx)),
                ));
                continue;
            }
            if text.trim().is_empty() {
                continue;
            }
            match parse_formula(text) {
                Err(e) => issues.push(Issue::new(
                    IssueSeverity::Error,
                    IssueKind::SyntaxError,
                    Some(idx),
                    row.var_name.trim(),
                    format!("{} {field}语法错误: {e}", row_display(doc, idx)),
                )),
                Ok(None) => {}
                Ok(Some(ast)) => {
                    let mut refs = Vec::new();
                    collect_vars(&ast, &mut refs);
                    let mut seen = HashSet::new();
                    for r in refs {
                        if !seen.insert(r.clone()) {
                            continue;
                        }
                        if r.eq_ignore_ascii_case("PI")
                            || builtin_names.contains(&r)
                            || meas_ids.contains(&r)
                            || param_names.contains(&r)
                        {
                            continue;
                        }
                        if let Some(&owner) = var_owner.get(&(sheet_ids[idx].clone(), r.clone())) {
                            row_edges.push(owner);
                        } else if var_sheets
                            .get(&r)
                            .is_some_and(|ss| ss.iter().any(|sid| sid != &sheet_ids[idx]))
                        {
                            // 跨计算表引用：不报未知变量、不建边（防误判
                            // 循环/前向），evaluate_tree 会明确报错，
                            // 下方求值段以 EvalError 呈现
                        } else if let Some(&owner) =
                            rtag_owner.get(&(sheet_ids[idx].clone(), r.to_ascii_uppercase()))
                        {
                            // 仅 R<数字> 形式才算行号引用（本表 R 标签）
                            let is_rtag = r.len() > 1
                                && (r.starts_with('R') || r.starts_with('r'))
                                && r[1..].chars().all(|c| c.is_ascii_digit());
                            if is_rtag {
                                row_edges.push(owner);
                            } else {
                                issues.push(unknown_var_issue(doc, idx, &r));
                            }
                        } else {
                            issues.push(unknown_var_issue(doc, idx, &r));
                        }
                    }
                    if field == "公式" {
                        let mut conflicts = Vec::new();
                        let empty_dims = HashMap::new();
                        let var_dims = var_dims_by_sheet
                            .get(&sheet_ids[idx])
                            .unwrap_or(&empty_dims);
                        let inferred = infer_dim(&ast, var_dims, &mut conflicts);
                        for c in conflicts {
                            issues.push(Issue::new(
                                IssueSeverity::Warning,
                                IssueKind::UnitConflict,
                                Some(idx),
                                row.var_name.trim(),
                                format!("{} 单位冲突: {c}", row_display(doc, idx)),
                            ));
                        }
                        // 纯引用/无裸数字时，结果量纲应与本行单位一致
                        if let (Some(inf), Some(row_dim)) = (inferred, unit_dim(&row.unit)) {
                            if inf != DIMLESS && inf != row_dim && !has_bare_number(&ast) {
                                issues.push(Issue::new(
                                    IssueSeverity::Warning,
                                    IssueKind::UnitConflict,
                                    Some(idx),
                                    row.var_name.trim(),
                                    format!(
                                        "{} 单位冲突: 公式引用结果量纲为 {}，本行单位为「{}」({})",
                                        row_display(doc, idx),
                                        dim_label(inf),
                                        row.unit.trim(),
                                        dim_label(row_dim)
                                    ),
                                ));
                            }
                        }
                    }
                }
            }
        }
        row_edges.sort_unstable();
        row_edges.dedup();
        edges.insert(idx, row_edges);
    }

    // ---- 循环引用（DFS 找环，每环报一条） ----
    let cycles = find_cycles(&edges);
    let mut in_cycle: HashSet<usize> = HashSet::new();
    for cycle in &cycles {
        for &i in cycle {
            in_cycle.insert(i);
        }
        let path: Vec<String> = cycle.iter().map(|&i| row_display(doc, i)).collect();
        issues.push(Issue::new(
            IssueSeverity::Error,
            IssueKind::CircularReference,
            cycle.first().copied(),
            cycle
                .first()
                .map(|&i| doc.rows[i].var_name.trim().to_string())
                .unwrap_or_default(),
            format!("循环引用: {} → 回到起点", path.join(" → ")),
        ));
    }

    // ---- 前向引用（引用下方行，且不在环内） ----
    for (&idx, targets) in &edges {
        for &t in targets {
            if t > idx && !(in_cycle.contains(&idx) && in_cycle.contains(&t)) {
                issues.push(Issue::new(
                    IssueSeverity::Error,
                    IssueKind::ForwardReference,
                    Some(idx),
                    doc.rows[t].var_name.trim(),
                    format!(
                        "{} 引用了下方才定义的 {}，求值顺序不支持，请上移被引用行",
                        row_display(doc, idx),
                        row_display(doc, t)
                    ),
                ));
            }
        }
    }

    // ---- 求值：负数异常 + 未被上述检查解释的求值错误 ----
    let mut rows_with_error: HashSet<usize> = issues
        .iter()
        .filter(|i| i.is_error())
        .filter_map(|i| i.row_index)
        .collect();
    rows_with_error.extend(in_cycle.iter().copied());
    let evals = evaluate_tree(doc);
    for (idx, (row, ev)) in doc.rows.iter().zip(evals.iter()).enumerate() {
        if row.kind != RowKind::Item {
            continue;
        }
        match &ev.subtotal {
            Ok(v) if *v < -1e-9 => issues.push(Issue::new(
                IssueSeverity::Warning,
                IssueKind::NegativeValue,
                Some(idx),
                row.var_name.trim(),
                format!(
                    "{} 工程量为负数: {v} {}，请核对扣减是否过量",
                    row_display(doc, idx),
                    row.unit.trim()
                ),
            )),
            Err(e) if !rows_with_error.contains(&idx) => issues.push(Issue::new(
                IssueSeverity::Error,
                IssueKind::EvalError,
                Some(idx),
                row.var_name.trim(),
                format!("{} 求值错误: {e}", row_display(doc, idx)),
            )),
            _ => {}
        }
        if let Ok(cv) = ev.count_value {
            if cv < -1e-9 {
                issues.push(Issue::new(
                    IssueSeverity::Warning,
                    IssueKind::NegativeValue,
                    Some(idx),
                    row.var_name.trim(),
                    format!("{} 系数为负数: {cv}", row_display(doc, idx)),
                ));
            }
        }
    }

    issues.sort_by_key(|i| i.row_index.unwrap_or(usize::MAX));
    issues
}

fn unknown_var_issue(doc: &ProjectDoc, idx: usize, name: &str) -> Issue {
    Issue::new(
        IssueSeverity::Error,
        IssueKind::UnknownVariable,
        Some(idx),
        name,
        format!(
            "{} 引用了未知变量 '{name}'（无此引用代码/量测/行号）",
            row_display(doc, idx)
        ),
    )
}

/// 在引用图中找环，返回去重后的环（每环为行下标序列）。
fn find_cycles(edges: &HashMap<usize, Vec<usize>>) -> Vec<Vec<usize>> {
    #[derive(Clone, Copy, PartialEq)]
    enum Mark {
        White,
        Gray,
        Black,
    }
    fn dfs(
        node: usize,
        edges: &HashMap<usize, Vec<usize>>,
        marks: &mut HashMap<usize, Mark>,
        stack: &mut Vec<usize>,
        cycles: &mut Vec<Vec<usize>>,
        seen_keys: &mut HashSet<Vec<usize>>,
    ) {
        marks.insert(node, Mark::Gray);
        stack.push(node);
        if let Some(targets) = edges.get(&node) {
            for &t in targets {
                match marks.get(&t).copied().unwrap_or(Mark::White) {
                    Mark::Gray => {
                        if let Some(pos) = stack.iter().position(|&x| x == t) {
                            let cycle: Vec<usize> = stack[pos..].to_vec();
                            let mut key = cycle.clone();
                            key.sort_unstable();
                            if seen_keys.insert(key) {
                                cycles.push(cycle);
                            }
                        }
                    }
                    Mark::White => dfs(t, edges, marks, stack, cycles, seen_keys),
                    Mark::Black => {}
                }
            }
        }
        stack.pop();
        marks.insert(node, Mark::Black);
    }

    let mut marks: HashMap<usize, Mark> = HashMap::new();
    let mut stack = Vec::new();
    let mut cycles = Vec::new();
    let mut seen_keys = HashSet::new();
    let mut nodes: Vec<usize> = edges.keys().copied().collect();
    nodes.sort_unstable();
    for n in nodes {
        if marks.get(&n).copied().unwrap_or(Mark::White) == Mark::White {
            dfs(
                n,
                edges,
                &mut marks,
                &mut stack,
                &mut cycles,
                &mut seen_keys,
            );
        }
    }
    cycles
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CalcRow, MeasureKind, MeasurementRecord, Specialty};

    fn doc_with(rows: Vec<CalcRow>) -> ProjectDoc {
        ProjectDoc {
            schema_version: 2,
            project_name: "测试".into(),
            expr_decimals: 4,
            total_decimals: 3,
            rows,
            drawings: Vec::new(),
            measurements: Vec::new(),
            mappings: Vec::new(),
            custom_templates: Vec::new(),
            parameters: Vec::new(),
            diff_records: Vec::new(),
            layer_assignments: Vec::new(),
            sheets: Vec::new(),
            folders: Vec::new(),
            active_sheet_id: String::new(),
        }
    }

    #[test]
    fn parameter_refs_are_known_and_conflicts_flagged() {
        use crate::{ProjectParameter, Specialty, default_parameters};
        let mut doc = doc_with(vec![CalcRow::item(
            1,
            Specialty::Civil,
            "",
            "墙",
            "42*层高*墙厚*保温系数",
            "1",
            "m³",
            "",
        )]);
        doc.parameters = default_parameters();
        let issues = check_project(&doc);
        assert!(
            !issues.iter().any(|i| i.kind == IssueKind::UnknownVariable),
            "参数引用不应报未知变量: {issues:?}"
        );
        // 参数与内置常量同名 + 重名 -> 报错
        doc.parameters
            .push(ProjectParameter::new("Φ20", 1.0, "kg/m"));
        doc.parameters.push(ProjectParameter::new("层高", 3.3, "m"));
        let issues = check_project(&doc);
        assert!(
            issues
                .iter()
                .filter(|i| i.kind == IssueKind::DuplicateVarName)
                .count()
                >= 2,
            "{issues:?}"
        );
    }

    fn kinds(issues: &[Issue]) -> Vec<IssueKind> {
        issues.iter().map(|i| i.kind).collect()
    }

    #[test]
    fn clean_default_doc_has_no_errors() {
        let issues = check_project(&ProjectDoc::default());
        assert!(
            issues.iter().all(|i| !i.is_error()),
            "unexpected: {issues:?}"
        );
    }

    #[test]
    fn syntax_unknown_duplicate_empty() {
        let mut dangling = CalcRow::item(1, Specialty::Civil, "A", "甲", "1+*2", "1", "m", "");
        dangling.source_measurement_id = Some("D01_M999".into());
        let doc = doc_with(vec![
            dangling,
            CalcRow::item(
                1,
                Specialty::Civil,
                "A",
                "乙",
                "不存在的变量*2",
                "1",
                "m",
                "",
            ),
            CalcRow::item(1, Specialty::Civil, "", "丙", "", "1", "m", ""),
        ]);
        let ks = kinds(&check_project(&doc));
        assert!(ks.contains(&IssueKind::SyntaxError), "{ks:?}");
        assert!(ks.contains(&IssueKind::UnknownVariable), "{ks:?}");
        assert!(ks.contains(&IssueKind::DuplicateVarName), "{ks:?}");
        assert!(ks.contains(&IssueKind::EmptyReference), "{ks:?}");
        assert!(ks.contains(&IssueKind::EmptyFormula), "{ks:?}");
    }

    #[test]
    fn cycle_and_self_reference() {
        let doc = doc_with(vec![
            CalcRow::item(1, Specialty::Civil, "A", "甲", "B+1", "1", "m", ""),
            CalcRow::item(1, Specialty::Civil, "B", "乙", "A+1", "1", "m", ""),
            CalcRow::item(1, Specialty::Civil, "C", "丙", "C*2", "1", "m", ""),
        ]);
        let issues = check_project(&doc);
        let cycles: Vec<_> = issues
            .iter()
            .filter(|i| i.kind == IssueKind::CircularReference)
            .collect();
        assert_eq!(cycles.len(), 2, "{issues:?}");
        // 环内不应再重复报前向引用
        assert!(
            !kinds(&issues).contains(&IssueKind::ForwardReference),
            "{issues:?}"
        );
    }

    #[test]
    fn unit_conflict_direct_and_add() {
        let meas = MeasurementRecord {
            id: "D01_M001".into(),
            drawing_id: "D01".into(),
            layer: "ROOM".into(),
            kind: MeasureKind::Area,
            raw_value: 20.0,
            unit: "m²".into(),
            label: "面积".into(),
        };
        let mut doc = doc_with(vec![
            // 面积量测直接填进 m 行 -> 冲突
            CalcRow::item_from_measurement(
                1,
                Specialty::Decoration,
                "地面长度?",
                "D01_M001",
                "m",
                "",
                &meas,
            ),
            CalcRow::item(
                1,
                Specialty::Decoration,
                "S地",
                "地面",
                "D01_M001",
                "1",
                "m²",
                "",
            ),
            CalcRow::item(1, Specialty::Decoration, "L边", "边长", "5", "1", "m", ""),
            // m² + m -> 冲突
            CalcRow::item(
                1,
                Specialty::Decoration,
                "",
                "乱加",
                "S地+L边",
                "1",
                "m²",
                "",
            ),
            // 面积*厚度裸数字 -> 不误报
            CalcRow::item(
                1,
                Specialty::Decoration,
                "",
                "找平",
                "S地*0.03[厚]",
                "1",
                "m³",
                "",
            ),
        ]);
        doc.measurements = vec![meas];
        let issues = check_project(&doc);
        let unit_rows: Vec<_> = issues
            .iter()
            .filter(|i| i.kind == IssueKind::UnitConflict)
            .filter_map(|i| i.row_index)
            .collect();
        assert_eq!(unit_rows, vec![0, 3], "{issues:?}");
    }

    #[test]
    fn settlement_unit_warning_wall_m2_door_area() {
        let doc = doc_with(vec![
            // 墙按 m²、门窗按 m²、抹灰按 m³：三行都应警告
            CalcRow::item(1, Specialty::Civil, "", "砌体墙", "42*3", "1", "m²", ""),
            CalcRow::item(
                1,
                Specialty::Civil,
                "",
                "门 900×2100",
                "1.89",
                "1",
                "m²",
                "",
            ),
            CalcRow::item(
                1,
                Specialty::Decoration,
                "",
                "墙面抹灰",
                "100",
                "1",
                "m³",
                "",
            ),
            // 正确口径：墙 m³、门樘、墙面 m²、梁/柱纵筋 kg 不警告
            CalcRow::item(1, Specialty::Civil, "", "柱混凝土", "2", "1", "m³", ""),
            CalcRow::item(1, Specialty::Civil, "", "窗 1500×1500", "4", "1", "樘", ""),
            CalcRow::item(1, Specialty::Rebar, "", "梁纵筋", "100", "1", "kg", ""),
        ]);
        let issues = check_project(&doc);
        let rows: Vec<_> = issues
            .iter()
            .filter(|i| i.kind == IssueKind::UnitConflict && i.message.contains("结算口径"))
            .filter_map(|i| i.row_index)
            .collect();
        assert_eq!(rows, vec![0, 1, 2], "{issues:?}");
    }

    #[test]
    fn negative_and_forward_and_eval_error() {
        let doc = doc_with(vec![
            CalcRow::item(1, Specialty::Civil, "", "扣过头", "10-25", "1", "m³", ""),
            CalcRow::item(
                1,
                Specialty::Civil,
                "",
                "引用下方",
                "下方量*2",
                "1",
                "m",
                "",
            ),
            CalcRow::item(1, Specialty::Civil, "下方量", "下方", "3", "1", "m", ""),
            CalcRow::item(1, Specialty::Civil, "", "除零", "1/0", "1", "m", ""),
        ]);
        let ks = kinds(&check_project(&doc));
        assert!(ks.contains(&IssueKind::NegativeValue), "{ks:?}");
        assert!(ks.contains(&IssueKind::ForwardReference), "{ks:?}");
        assert!(ks.contains(&IssueKind::EvalError), "{ks:?}");
    }

    #[test]
    fn multi_sheet_duplicate_var_and_cross_reference() {
        // beta.8：同名 var 不同表不冲突；同表重复报错；跨表引用
        // 报 EvalError 且文案明确，不报未知变量/前向/循环
        let mut doc = doc_with(vec![
            CalcRow::item(1, Specialty::Civil, "V墙", "表一墙", "10", "1", "m³", ""),
            CalcRow::item(1, Specialty::Civil, "", "表一引用", "V墙+R1", "1", "m³", ""),
        ]);
        doc.ensure_sheets();
        let s2 = doc.add_sheet("表二", "");
        let mut own = CalcRow::item(1, Specialty::Civil, "V墙", "表二墙", "3", "1", "m³", "");
        own.sheet_id = s2.clone();
        let mut use_own =
            CalcRow::item(1, Specialty::Civil, "", "表二引用", "V墙+R1", "1", "m³", "");
        use_own.sheet_id = s2.clone();
        doc.rows.extend([own, use_own]);
        let issues = check_project(&doc);
        assert!(
            !issues.iter().any(|i| i.kind == IssueKind::DuplicateVarName),
            "同名 var 不同表不冲突: {issues:?}"
        );
        assert!(issues.is_empty(), "两表各自引用/R1 无问题: {issues:?}");

        // 表二再加同名 V墙 -> 同表重复报错
        let mut dup = CalcRow::item(1, Specialty::Civil, "V墙", "表二重墙", "4", "1", "m³", "");
        dup.sheet_id = s2.clone();
        doc.rows.push(dup);
        let issues = check_project(&doc);
        assert!(
            issues
                .iter()
                .any(|i| i.kind == IssueKind::DuplicateVarName && i.row_index == Some(4)),
            "同表重复报错: {issues:?}"
        );

        // 表二引用只在表一定义的变量 -> 跨表 EvalError，无未知变量
        doc.rows[0].var_name = "V独有".into();
        doc.rows[1].formula = "V独有".into();
        let mut cross = CalcRow::item(
            1,
            Specialty::Civil,
            "",
            "跨表引用",
            "V独有*2",
            "1",
            "m³",
            "",
        );
        cross.sheet_id = s2;
        doc.rows.push(cross);
        let issues = check_project(&doc);
        let cross_issues: Vec<_> = issues.iter().filter(|i| i.row_index == Some(5)).collect();
        assert_eq!(cross_issues.len(), 1, "{issues:?}");
        assert_eq!(cross_issues[0].kind, IssueKind::EvalError);
        assert!(
            cross_issues[0]
                .message
                .contains("跨计算表引用 'V独有'（在「计算表1」），一期不支持"),
            "{}",
            cross_issues[0].message
        );
        assert!(
            !issues.iter().any(|i| i.kind == IssueKind::UnknownVariable),
            "跨表引用不报未知变量: {issues:?}"
        );
    }
}

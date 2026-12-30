//! 计算书拖拽填充（beta.7）：选中行作种子，向下填充后续行。
//!
//! 可填充列只有部位/项目名称/计算公式/件数/单位/备注六列；
//! 编号（自动编号/自定义编号）、工程量（公式求值结果）、引用
//! 代码（变量名，填充会重名串行）、来源（量测追溯）、状态
//! （核对状态）禁止填充——这些列在 11 列显示序中没有对应的
//! [`FillColumn`] 变体，app 用 [`FillColumn::from_table_pos`]
//! 把列序映射过来，`None` 即禁止填充。
//!
//! 填充语义（与电子表格拖拽填充同习惯，但公式列绝不改写）：
//! - 单种子、文本列（部位/名称/备注）：最后一个数字段默认
//!   逐级 +1 递增（beta.9 用户实测：`1区` 下拉 9 行应得
//!   `2区`…`9区`，与 Excel 一致，保前导零位宽）；无数字
//!   纯文本原样复制。
//! - 两行种子、文本列：两行中最后一个数字
//!   段（整数或小数）按差值递增，如 `1区`/`2区` → `3区`/`4区`、
//!   `A01`/`A02` → `A03`/`A04`（保留前导零位宽）；无数字段、
//!   或两行数字段前后缀不一致时交替复制两行种子，不臆造规律。
//! - 公式/件数/单位列（[`fill_values_for`]）：种子原样循环复制，
//!   数字绝不递增——公式 `10*2`/`20*2` 填充不得变成 `30*2`，
//!   件数 `1`/`2` 不得变成 `3`/`4`（改量必须人工改公式）。
//! - 三行以上种子：按种子顺序循环复制（不做趋势外推）。
//!
//! 返回值长度恒为 `count`（种子为空时返回 `count` 个空串，
//! 调用方按下标写入不会越界）；`count == 0` 返回空 vec。

/// 可拖拽填充的计算书列（11 列显示序中的子集，见模块头）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FillColumn {
    /// 项目名称（pos 1，beta.9 列序名称在部位前）
    Name,
    /// 部位（pos 2）
    Location,
    /// 计算公式（pos 3）：原样复制，数字不递增
    Formula,
    /// 件数（pos 4）：原样复制，数字不递增
    Count,
    /// 单位（pos 5）：原样复制
    Unit,
    /// 备注（pos 10）
    Note,
}

impl FillColumn {
    /// 列中文名（界面提示用）。
    pub fn label(&self) -> &'static str {
        match self {
            FillColumn::Location => "部位",
            FillColumn::Name => "项目名称",
            FillColumn::Formula => "计算公式",
            FillColumn::Count => "件数",
            FillColumn::Unit => "单位",
            FillColumn::Note => "备注",
        }
    }

    /// 11 列显示序（编号/项目名称/部位/计算公式/件数/单位/
    /// 工程量/引用/来源/状态/备注，beta.9 名称与部位互换）→
    /// 可填充列；编号(0)/工程量(6)/引用(7)/来源(8)/状态(9)
    /// 及越界 pos 返回 `None`（禁止填充）。
    pub fn from_table_pos(pos: usize) -> Option<Self> {
        match pos {
            1 => Some(FillColumn::Name),
            2 => Some(FillColumn::Location),
            3 => Some(FillColumn::Formula),
            4 => Some(FillColumn::Count),
            5 => Some(FillColumn::Unit),
            10 => Some(FillColumn::Note),
            _ => None,
        }
    }

    /// 该显示列是否允许拖拽填充（见 [`FillColumn::from_table_pos`]）。
    pub fn is_fillable_pos(pos: usize) -> bool {
        Self::from_table_pos(pos).is_some()
    }

    /// 本列是否可填充：枚举变体本身即白名单，恒为 true；
    /// 禁止列没有变体，用 [`FillColumn::is_fillable_pos`] 判断。
    pub fn is_fillable(&self) -> bool {
        true
    }

    /// 本列填充时是否允许数字递增：仅部位/名称/备注文本列；
    /// 公式/件数/单位原样复制（见模块头）。
    pub fn allows_numeric_increment(&self) -> bool {
        matches!(
            self,
            FillColumn::Location | FillColumn::Name | FillColumn::Note
        )
    }
}

/// 文本列填充：单种子末尾数字段默认 +1 递增（无数字复制）、
/// 两行种子按差递增（无数字交替复制）、三行以上循环复制。
/// 公式/件数/单位列请用 [`fill_values_for`]，不要直接用
/// 本函数（会改写公式中的数字）。
pub fn fill_values(seeds: &[String], count: usize) -> Vec<String> {
    if count == 0 {
        return Vec::new();
    }
    if seeds.is_empty() {
        return vec![String::new(); count];
    }
    if seeds.len() == 1 {
        // beta.9 单种子递增：以种子为首行、步长 +1 生成后续行
        // （1区→2区3区…）；无数字段返回 None 走原样复制。
        // 小数种子同理 +1（1.5层→2.5层），与 Excel 一致。
        if let Some(values) = single_seed_incremented(&seeds[0], count) {
            return values;
        }
    }
    if seeds.len() == 2 {
        if let Some(values) = incremented_values(&seeds[0], &seeds[1], count) {
            return values;
        }
    }
    cycle_values(seeds, count)
}

/// 按列填充：公式/件数/单位种子原样循环复制（数字不递增）；
/// 部位/名称/备注走 [`fill_values`] 的递增语义。
pub fn fill_values_for(column: FillColumn, seeds: &[String], count: usize) -> Vec<String> {
    if column.allows_numeric_increment() {
        fill_values(seeds, count)
    } else if count == 0 {
        Vec::new()
    } else if seeds.is_empty() {
        vec![String::new(); count]
    } else {
        cycle_values(seeds, count)
    }
}

fn cycle_values(seeds: &[String], count: usize) -> Vec<String> {
    (0..count).map(|i| seeds[i % seeds.len()].clone()).collect()
}

/// 单种子数字递增（beta.9）：最后一个数字段逐级 +1，
/// 整数保前导零位宽（A01→A02…A09→A10 位宽自然增长），
/// 小数保小数位（1.5→2.5）。无数字段返回 None（原样复制）。
fn single_seed_incremented(seed: &str, count: usize) -> Option<Vec<String>> {
    let (prefix, num, suffix) = last_number_span(seed)?;
    if let Ok(a) = num.parse::<i64>() {
        let width = if num.len() > 1 && num.starts_with('0') {
            num.len()
        } else {
            0
        };
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let v = a.checked_add(i as i64 + 1)?;
            let digits = if width > 0 && v >= 0 {
                format!("{v:0width$}")
            } else {
                v.to_string()
            };
            out.push(format!("{prefix}{digits}{suffix}"));
        }
        return Some(out);
    }
    let a: f64 = num.parse().ok()?;
    if !a.is_finite() {
        return None;
    }
    let decimals = decimal_places(num);
    Some(
        (0..count)
            .map(|i| {
                let v = a + (i as f64 + 1.0);
                format!("{prefix}{v:.decimals$}{suffix}")
            })
            .collect(),
    )
}

/// 两行种子数字递增：取两行各自最后一个数字段（整数或小数），
/// 前后缀必须完全一致才递增，否则 None（调用方交替复制）。
/// 生成值 = 首行数字 + 差值 × (i+1)，即紧接第二行之后延续。
fn incremented_values(first: &str, second: &str, count: usize) -> Option<Vec<String>> {
    let (prefix_a, num_a, suffix_a) = last_number_span(first)?;
    let (prefix_b, num_b, suffix_b) = last_number_span(second)?;
    if prefix_a != prefix_b || suffix_a != suffix_b {
        return None;
    }
    // 整数路径：精确且保留前导零位宽（A01/A02 → A03）
    if let (Ok(a), Ok(b)) = (num_a.parse::<i64>(), num_b.parse::<i64>()) {
        let step = b.checked_sub(a)?;
        let width = if (num_a.len() > 1 && num_a.starts_with('0'))
            || (num_b.len() > 1 && num_b.starts_with('0'))
        {
            num_a.len().max(num_b.len())
        } else {
            0
        };
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let v = b.checked_add(step.checked_mul(i as i64 + 1)?)?;
            let digits = if width > 0 && v >= 0 {
                format!("{v:0width$}")
            } else {
                v.to_string()
            };
            out.push(format!("{prefix_a}{digits}{suffix_a}"));
        }
        return Some(out);
    }
    // 小数路径：保留两行中较多的小数位（1.5/2.5 → 3.5/4.5）
    let a: f64 = num_a.parse().ok()?;
    let b: f64 = num_b.parse().ok()?;
    if !a.is_finite() || !b.is_finite() {
        return None;
    }
    let decimals = decimal_places(num_a).max(decimal_places(num_b));
    let step = b - a;
    Some(
        (0..count)
            .map(|i| {
                let v = b + step * (i as f64 + 1.0);
                format!("{prefix_a}{v:.decimals$}{suffix_a}")
            })
            .collect(),
    )
}

fn decimal_places(num: &str) -> usize {
    num.split_once('.').map_or(0, |(_, frac)| frac.len())
}

/// 最后一个数字段的 (前缀, 数字文本, 后缀)：数字段为连续
/// ASCII 数字，可含一个小数点（点后须有数字才并入）。
/// 无数字返回 None。负号不并入（`区-1`/`区-2` 前缀同为 `区-`，
/// 递增为 `区-3`，与直觉一致）。
fn last_number_span(s: &str) -> Option<(&str, &str, &str)> {
    let bytes = s.as_bytes();
    let mut end = None;
    for i in (0..bytes.len()).rev() {
        if bytes[i].is_ascii_digit() {
            end = Some(i + 1);
            break;
        }
    }
    let end = end?;
    let mut start = end;
    while start > 0 && bytes[start - 1].is_ascii_digit() {
        start -= 1;
    }
    // 小数：整数段前是 '.' 且点前还有数字时并入（如 1.5）
    if start >= 2 && bytes[start - 1] == b'.' && bytes[start - 2].is_ascii_digit() {
        start -= 1;
        while start > 0 && bytes[start - 1].is_ascii_digit() {
            start -= 1;
        }
    }
    Some((&s[..start], &s[start..end], &s[end..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seeds(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn single_seed_increments_by_one() {
        // 纯文本无数字：原样复制
        assert_eq!(fill_values(&seeds(&["一层"]), 3), ["一层", "一层", "一层"]);
        assert_eq!(fill_values(&seeds(&["东区"]), 2), ["东区", "东区"]);
        // beta.9 用户实测规格：1区 下拉 8 行得 2区…9区（连种子共 9 行 1区到 9区）
        assert_eq!(
            fill_values(&seeds(&["1区"]), 8),
            ["2区", "3区", "4区", "5区", "6区", "7区", "8区", "9区"]
        );
        // 名称/备注文本列单种子同样递增（与 Excel 一致）
        assert_eq!(fill_values(&seeds(&["墙1"]), 2), ["墙2", "墙3"]);
        assert_eq!(fill_values(&seeds(&["签证9"]), 2), ["签证10", "签证11"]);
        // 保前导零位宽，溢出位宽自然增长
        assert_eq!(fill_values(&seeds(&["A01"]), 3), ["A02", "A03", "A04"]);
        assert_eq!(fill_values(&seeds(&["A09"]), 2), ["A10", "A11"]);
        assert_eq!(fill_values(&seeds(&["A099"]), 1), ["A100"]);
        // 只递增最后一个数字段
        assert_eq!(fill_values(&seeds(&["1#楼2区"]), 2), ["1#楼3区", "1#楼4区"]);
        // 小数 +1 保小数位
        assert_eq!(fill_values(&seeds(&["1.5层"]), 2), ["2.5层", "3.5层"]);
        // 经 fill_values_for 的文本列单种子递增、公式/件数/单位不递增
        assert_eq!(
            fill_values_for(FillColumn::Location, &seeds(&["1区"]), 3),
            ["2区", "3区", "4区"]
        );
        assert_eq!(
            fill_values_for(FillColumn::Name, &seeds(&["砌体墙1"]), 2),
            ["砌体墙2", "砌体墙3"]
        );
        assert_eq!(
            fill_values_for(FillColumn::Note, &seeds(&["备注1"]), 1),
            ["备注2"]
        );
    }

    #[test]
    fn two_seeds_increment_last_number() {
        // 规格例：1区,2区 → 3区,4区
        assert_eq!(
            fill_values(&seeds(&["1区", "2区"]), 3),
            ["3区", "4区", "5区"]
        );
        // 数字在末尾、步长非 1、递减、前导零位宽
        assert_eq!(fill_values(&seeds(&["A1", "A3"]), 2), ["A5", "A7"]);
        assert_eq!(fill_values(&seeds(&["5层", "4层"]), 2), ["3层", "2层"]);
        assert_eq!(
            fill_values(&seeds(&["A01", "A02"]), 2),
            ["A03", "A04"],
            "保留前导零位宽"
        );
        assert_eq!(fill_values(&seeds(&["A099", "A100"]), 1), ["A101"]);
        // 小数步长
        assert_eq!(
            fill_values(&seeds(&["1.5层", "2.5层"]), 2),
            ["3.5层", "4.5层"]
        );
        // 只递增最后一个数字段，前面的数字不动
        assert_eq!(fill_values(&seeds(&["1#楼2区", "1#楼3区"]), 1), ["1#楼4区"]);
        // 两行数字相同：步长 0，原样延续
        assert_eq!(fill_values(&seeds(&["1区", "1区"]), 2), ["1区", "1区"]);
    }

    #[test]
    fn two_seeds_without_number_alternate() {
        assert_eq!(
            fill_values(&seeds(&["东区", "西区"]), 4),
            ["东区", "西区", "东区", "西区"]
        );
        // 中文数字不是阿拉伯数字段：交替复制，不臆造递增
        assert_eq!(
            fill_values(&seeds(&["一层", "二层"]), 3),
            ["一层", "二层", "一层"]
        );
        // 一行有数字一行没有 / 前后缀不一致：交替复制
        assert_eq!(
            fill_values(&seeds(&["1区", "西区"]), 3),
            ["1区", "西区", "1区"]
        );
        assert_eq!(
            fill_values(&seeds(&["1区", "2层"]), 3),
            ["1区", "2层", "1区"]
        );
    }

    #[test]
    fn formula_count_unit_never_increment() {
        // 公式列原样复制种子循环：10*2/20*2 不得递增成 30*2
        assert_eq!(
            fill_values_for(FillColumn::Formula, &seeds(&["10*2", "20*2"]), 3),
            ["10*2", "20*2", "10*2"]
        );
        assert_eq!(
            fill_values_for(FillColumn::Formula, &seeds(&["10*0.24"]), 2),
            ["10*0.24", "10*0.24"]
        );
        // 件数/单位同样原样循环
        assert_eq!(
            fill_values_for(FillColumn::Count, &seeds(&["1", "2"]), 3),
            ["1", "2", "1"]
        );
        assert_eq!(
            fill_values_for(FillColumn::Unit, &seeds(&["m³", "m²"]), 3),
            ["m³", "m²", "m³"]
        );
        // 文本列经 fill_values_for 仍递增
        assert_eq!(
            fill_values_for(FillColumn::Location, &seeds(&["1区", "2区"]), 2),
            ["3区", "4区"]
        );
        assert_eq!(
            fill_values_for(FillColumn::Name, &seeds(&["墙1", "墙2"]), 1),
            ["墙3"]
        );
        assert_eq!(
            fill_values_for(FillColumn::Note, &seeds(&["签证1", "签证2"]), 1),
            ["签证3"]
        );
    }

    #[test]
    fn fillable_columns_whitelist() {
        // 11 列序（beta.9）：编号/名称/部位/公式/件数/单位/工程量/引用/来源/状态/备注
        let fillable: Vec<bool> = (0..11).map(FillColumn::is_fillable_pos).collect();
        assert_eq!(
            fillable,
            [
                false, // 编号禁止
                true,  // 项目名称
                true,  // 部位
                true,  // 计算公式
                true,  // 件数
                true,  // 单位
                false, // 工程量禁止
                false, // 引用禁止
                false, // 来源禁止
                false, // 状态禁止
                true,  // 备注
            ]
        );
        assert_eq!(FillColumn::from_table_pos(1), Some(FillColumn::Name));
        assert_eq!(FillColumn::from_table_pos(2), Some(FillColumn::Location));
        assert_eq!(FillColumn::from_table_pos(10), Some(FillColumn::Note));
        assert_eq!(FillColumn::from_table_pos(11), None);
        assert!(FillColumn::Location.is_fillable());
        assert!(FillColumn::Location.allows_numeric_increment());
        assert!(!FillColumn::Formula.allows_numeric_increment());
    }

    #[test]
    fn edge_cases_empty_and_many_seeds() {
        assert!(fill_values(&seeds(&["1区"]), 0).is_empty());
        assert_eq!(fill_values(&[], 2), ["", ""], "无种子返回等长空串");
        assert_eq!(fill_values_for(FillColumn::Formula, &[], 2), ["", ""]);
        // 三行以上种子循环复制，不外推
        assert_eq!(
            fill_values(&seeds(&["1区", "2区", "3区"]), 4),
            ["1区", "2区", "3区", "1区"]
        );
    }
}

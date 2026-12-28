//! 层高表/标高解析（beta.27）：从图纸文字解析各层层高与楼面标高，
//! 供 app 预填分幅层高/工程参数「层高」，免得用户对着说明逐层手填。
//!
//! 识别口径（只认明示，不猜）：
//! - 「六至十一层层高5.5m」「6~11层层高 5500mm」「二层层高3.6米」
//!   「标准层层高3.0m」（无楼层 = 通用层高，作兜底）；
//! - 「六层楼面标高23.400m」类标高：相邻层标高差推导层高
//!   （`height_derived_from_elevation` 明示为推导值）；
//! - 层高表表格行：表头文字（含「层高表」，或「层号/楼层」+
//!   「标高/层高」）之后的行「六层 23.400 5.500」（标高+层高）
//!   或拆成单元格的连续文字 `["六层", "23.400", "5.500"]`；
//!   无表头上下文的裸数字行不解析，避免把面积/尺寸误作层高。
//!
//! 层高数值须落在 1.8–20m（无单位且 ≥1000 按 mm 换算，如
//! 5500→5.5）；净高/墙高/门高/建筑高度不误入（只认「层高」
//! 关键词与表头上下文）。同一楼层多条冲突时
//! [`storey_height_for_floor`] 取范围最窄者、同宽取先出现者，
//! 全部条目仍返回供 app 展示核对，不擅自丢弃。

use serde::{Deserialize, Serialize};

/// 一条层高/标高记录。`floor_from/floor_to` 为覆盖楼层区间
/// （含两端，地下层为负）；两者皆 None = 通用（标准层/全楼层高）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoreyHeightEntry {
    #[serde(default)]
    pub floor_from: Option<i32>,
    #[serde(default)]
    pub floor_to: Option<i32>,
    /// 层高（m）；只有标高、推导不出时为 None
    #[serde(default)]
    pub height_m: Option<f64>,
    /// 楼面标高（m，相对 ±0.000）；无标高文字时为 None
    #[serde(default)]
    pub elevation_m: Option<f64>,
    /// 层高是否由相邻层标高差推导（非图纸明示层高，预填须明示）
    #[serde(default)]
    pub height_derived_from_elevation: bool,
    /// 来源文字（追溯/展示用）
    pub source_text: String,
    /// beta.33 A2 楼栋标识（如「1-1#」）：表名/来源文字含楼栋号时
    /// 记录，多栋层高表分组取值不混。旧数据默认空。
    #[serde(default)]
    pub building: String,
}

impl StoreyHeightEntry {
    /// 是否覆盖某层（通用条目覆盖全部层）。
    pub fn covers_floor(&self, floor: i32) -> bool {
        match (self.floor_from, self.floor_to) {
            (Some(a), Some(b)) => floor >= a.min(b) && floor <= a.max(b),
            (Some(a), None) => floor == a,
            (None, Some(b)) => floor == b,
            (None, None) => true,
        }
    }

    /// 覆盖区间宽度（通用条目最宽，选层高时优先级最低）。
    fn range_width(&self) -> i32 {
        match (self.floor_from, self.floor_to) {
            (Some(a), Some(b)) => (a - b).abs(),
            (Some(_), None) | (None, Some(_)) => 0,
            (None, None) => i32::MAX,
        }
    }

    /// 楼层标签：「六至十一层」「二层」「地下一层」「通用/标准层」。
    pub fn floor_label(&self) -> String {
        match (self.floor_from, self.floor_to) {
            (Some(a), Some(b)) if a != b => {
                format!("{}至{}层", floor_name(a), floor_name(b))
            }
            (Some(a), _) => format!("{}层", floor_name(a)),
            (None, Some(b)) => format!("{}层", floor_name(b)),
            (None, None) => "通用/标准层".to_string(),
        }
    }
}

fn floor_name(floor: i32) -> String {
    if floor < 0 {
        format!("地下{}", chinese_numeral(-floor))
    } else {
        chinese_numeral(floor)
    }
}

fn chinese_numeral(n: i32) -> String {
    const DIGITS: [&str; 10] = ["零", "一", "二", "三", "四", "五", "六", "七", "八", "九"];
    if (0..=9).contains(&n) {
        return DIGITS[n as usize].to_string();
    }
    if (10..=19).contains(&n) {
        return if n == 10 {
            "十".to_string()
        } else {
            format!("十{}", DIGITS[(n - 10) as usize])
        };
    }
    if (20..=99).contains(&n) {
        let tens = DIGITS[(n / 10) as usize];
        return if n % 10 == 0 {
            format!("{tens}十")
        } else {
            format!("{tens}十{}", DIGITS[(n % 10) as usize])
        };
    }
    n.to_string()
}

/// 解析楼层标签为层号：「六层」→6、「十一层」→11、「6F」→6、
/// 「F6」→6、「地下一层」→-1、「负二层」→-2、「首层」→1。
/// 识别不出（「顶层」「标准层」等）返回 None，不猜。
pub fn parse_floor_label(label: &str) -> Option<i32> {
    let t = normalize(label);
    let t = t.trim();
    if t.is_empty() {
        return None;
    }
    if t.contains("首层") || t == "一层" || t.eq_ignore_ascii_case("1f") {
        return Some(1);
    }
    // 地下X层 / 负X层
    for prefix in ["地下", "负"] {
        if let Some(rest) = t.strip_prefix(prefix) {
            let rest = rest.trim_start_matches('第').trim_end_matches('层');
            if let Some(n) = parse_floor_number(rest) {
                return Some(-n.abs());
            }
        }
    }
    // XF / FX（大小写不敏感）
    let up = t.to_ascii_uppercase();
    if let Some(num) = up.strip_suffix('F') {
        if let Ok(n) = num.trim().parse::<i32>() {
            return Some(n);
        }
    }
    if let Some(num) = up.strip_prefix('F') {
        if let Ok(n) = num.trim().parse::<i32>() {
            return Some(n);
        }
    }
    // 第X层 / X层 / X
    let core = t
        .trim_start_matches('第')
        .trim_end_matches('层')
        .trim_end_matches('楼');
    parse_floor_number(core)
}

fn parse_floor_number(s: &str) -> Option<i32> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(n) = s.parse::<i32>() {
        return (n != 0).then_some(n);
    }
    // 中文数字：一..九十九（两=2）
    let digit = |c: char| -> Option<i32> {
        Some(match c {
            '零' => 0,
            '一' => 1,
            '两' | '二' => 2,
            '三' => 3,
            '四' => 4,
            '五' => 5,
            '六' => 6,
            '七' => 7,
            '八' => 8,
            '九' => 9,
            _ => return None,
        })
    };
    let chars: Vec<char> = s.chars().collect();
    match chars.len() {
        1 => digit(chars[0]).filter(|n| *n > 0),
        2 if chars[0] == '十' => digit(chars[1]).map(|n| 10 + n),
        2 if chars[1] == '十' => digit(chars[0]).map(|n| n * 10),
        3 if chars[1] == '十' => Some(digit(chars[0])? * 10 + digit(chars[2])?),
        _ => None,
    }
}

/// 全角数字/标点归一、去空白（解析用；来源文字保留原文）。
/// 空白仅在两侧都是数字时保留一个（表格行「23.400 5.500」
/// 两数不能粘连），其余去掉（容「六 至 十一 层」式排版）。
fn normalize(s: &str) -> String {
    let mapped: Vec<char> = s
        .chars()
        .map(|c| match c {
            '０'..='９' => char::from_u32(c as u32 - '０' as u32 + '0' as u32).unwrap(),
            '．' => '.',
            '：' => ':',
            '，' => ',',
            '；' => ';',
            '～' | '〜' => '~',
            '—' | '–' | '－' => '-',
            c => c,
        })
        .collect();
    let mut out = String::new();
    for (i, &c) in mapped.iter().enumerate() {
        if c.is_whitespace() {
            let prev = mapped[..i].iter().rev().find(|p| !p.is_whitespace());
            let next = mapped[i + 1..].iter().find(|p| !p.is_whitespace());
            let digit_side = |p: Option<&char>| p.is_some_and(|p| p.is_ascii_digit() || *p == '.');
            // 「18F 84.500」楼层标签与标高值间的空格也保留，
            // 否则粘成 18F84.500 无法识别楼层与数值
            let floor_label_gap = prev.is_some_and(|p| *p == 'F' || *p == 'f')
                && next.is_some_and(|p| p.is_ascii_digit());
            if (digit_side(prev) && digit_side(next) || floor_label_gap) && !out.ends_with(' ') {
                out.push(' ');
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// 在归一文本中扫描数值：返回 (起始字节, 结束字节, 值)。
/// 支持 ±0.000、-3.600、23.400；紧跟字母的数字段（编号）跳过。
fn scan_numbers(text: &str) -> Vec<(usize, usize, f64)> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let starts = bytes[i].is_ascii_digit()
            || ((bytes[i] == b'-' || bytes[i] == b'+')
                && bytes.get(i + 1).is_some_and(|b| b.is_ascii_digit()))
            || text[i..].starts_with('±');
        if !starts {
            i += text[i..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
            continue;
        }
        // 编号数字段（M0921 的 0921）不作数值
        if text[..i]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_alphabetic())
        {
            i += 1;
            continue;
        }
        let start = i;
        if text[i..].starts_with('±') {
            i += '±'.len_utf8();
        } else if bytes[i] == b'-' || bytes[i] == b'+' {
            i += 1;
        }
        let mut seen_dot = false;
        while i < bytes.len() && (bytes[i].is_ascii_digit() || (bytes[i] == b'.' && !seen_dot)) {
            if bytes[i] == b'.' {
                seen_dot = true;
            }
            i += 1;
        }
        let raw = text[start..i].trim_start_matches('±');
        if let Ok(v) = raw.parse::<f64>() {
            // ±0.000 即 0；带符号的 ± 非零值不取（不确定正负）
            if !text[start..i].starts_with('±') || v == 0.0 {
                out.push((start, i, v));
            }
        }
    }
    out
}

/// 数值后紧跟的单位（mm/毫米/m/米），返回换算到米的值。
/// 无单位：层高语境下 ≥1000 按 mm、其余按 m；标高语境按 m。
fn to_meters(text: &str, end: usize, value: f64, height_context: bool) -> f64 {
    let rest = &text[end..];
    if rest.starts_with("mm") || rest.starts_with("毫米") {
        value / 1000.0
    } else if rest.starts_with('m') || rest.starts_with('米') {
        value
    } else if height_context && value.abs() >= 1000.0 {
        value / 1000.0
    } else {
        value
    }
}

fn plausible_height_m(v: f64) -> bool {
    v.is_finite() && (1.8..=20.0).contains(&v)
}

fn plausible_elevation_m(v: f64) -> bool {
    v.is_finite() && (-50.0..=500.0).contains(&v)
}

/// 归一文本中一处楼层提及：(起始字节, 结束字节, from, to)。
type FloorMention = (usize, usize, i32, i32);

/// 找文本中全部楼层提及：X至Y层 / X-Y层 / X~Y层 / 第X层 / X层 /
/// 地下X层 / XF。X 可为阿拉伯或中文数字。
fn find_floor_mentions(text: &str) -> Vec<FloorMention> {
    let mut out: Vec<FloorMention> = Vec::new();
    // 以「层」为锚向前解析
    for (layer_pos, _) in text.match_indices('层') {
        let before = &text[..layer_pos];
        // 地下X层
        if let Some(p) = before.rfind("地下") {
            if let Some(n) = parse_floor_number(&before[p + "地下".len()..]) {
                out.push((p, layer_pos + '层'.len_utf8(), -n.abs(), -n.abs()));
                continue;
            }
        }
        // 区间：A至B层 / A-B层 / A~B层 / A层至B层（B 在「层」前，
        // A 在连接词前，可带「层」）
        let mut handled = false;
        for sep in ["至", "到", "-", "~"] {
            // 连接词须在「层」前 12 字节内（B 最多三字中文/两位数）
            let Some(sep_pos) = before.rfind(sep) else {
                continue;
            };
            if layer_pos - (sep_pos + sep.len()) > 12 {
                continue;
            }
            let b_str = &before[sep_pos + sep.len()..];
            let Some(b) = parse_floor_number(b_str) else {
                continue;
            };
            // A：连接词前紧邻的数字段（可带「层/第」后缀在数字后）
            let a_end = sep_pos;
            let a_region = &before[..a_end];
            let a_region = a_region.strip_suffix('层').unwrap_or(a_region);
            let a_start = a_region
                .char_indices()
                .rev()
                .take_while(|(_, c)| c.is_ascii_digit() || "零一两二三四五六七八九十".contains(*c))
                .last()
                .map(|(i, _)| i);
            if let Some(a_start) = a_start {
                let a_str = a_region[a_start..].trim_start_matches('第');
                if let Some(a) = parse_floor_number(a_str) {
                    // 区间须合理（跨度 ≤80 层、防尺寸区间误读）
                    if (a - b).abs() <= 80 {
                        out.push((a_start, layer_pos + '层'.len_utf8(), a, b));
                        handled = true;
                    }
                }
            }
            if handled {
                break;
            }
        }
        if handled {
            continue;
        }
        // 单层：X层 / 第X层 / 首层
        if before.ends_with("首") {
            out.push((
                layer_pos - '首'.len_utf8(),
                layer_pos + '层'.len_utf8(),
                1,
                1,
            ));
            continue;
        }
        let num_start = before
            .char_indices()
            .rev()
            .take_while(|(_, c)| c.is_ascii_digit() || "零一两二三四五六七八九十".contains(*c))
            .last()
            .map(|(i, _)| i);
        if let Some(start) = num_start {
            let num_str = before[start..].trim_start_matches('第');
            // 「标准层/楼层/各层」等无数字不提及；数字须紧贴「层」
            if start + before[start..].len() == layer_pos {
                if let Some(n) = parse_floor_number(num_str) {
                    out.push((start, layer_pos + '层'.len_utf8(), n, n));
                }
            }
        }
    }
    // XF 形式（6F层高…）：F 前数字、F 后非字母数字
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    for (idx, &(pos, c)) in chars.iter().enumerate() {
        if c != 'F' && c != 'f' {
            continue;
        }
        if chars
            .get(idx + 1)
            .is_some_and(|(_, n)| n.is_ascii_alphanumeric())
        {
            continue;
        }
        let mut start = pos;
        let mut j = idx;
        while j > 0 && chars[j - 1].1.is_ascii_digit() {
            j -= 1;
            start = chars[j].0;
        }
        if start < pos {
            if let Ok(n) = text[start..pos].parse::<i32>() {
                if n != 0 && n.abs() <= 200 {
                    out.push((start, pos + 1, n, n));
                }
            }
        }
    }
    out.sort_by_key(|m| m.0);
    out.dedup();
    out
}

/// 关键词（层高/标高）之前最近的楼层提及（结束位置距关键词
/// ≤28 字节，容「六至十一层为标准层，层高…」式表述）。
fn floor_before(text: &str, keyword_pos: usize) -> Option<(i32, i32)> {
    find_floor_mentions(&text[..keyword_pos])
        .into_iter()
        .filter(|m| keyword_pos - m.1 <= 28)
        .max_by_key(|m| m.1)
        .map(|m| (m.2, m.3))
}

/// 关键词之后第一个数值（容「为/是/:/约」间隔，距关键词 ≤16 字节）。
fn value_after(text: &str, keyword_end: usize) -> Option<(usize, f64)> {
    scan_numbers(&text[keyword_end..])
        .into_iter()
        .find(|(s, _, _)| *s <= 16)
        .map(|(s, e, v)| {
            (keyword_end + e, {
                let _ = s;
                v
            })
        })
}

/// beta.33 A2 从表名/来源文字提取楼栋标识（如「1-1#」「1-2#栋」→「1-1#」）
pub fn building_tag_in_text(text: &str) -> Option<String> {
    let t = normalize(text);
    let bytes: Vec<char> = t.chars().collect();
    for i in 0..bytes.len() {
        if bytes[i] == '#' && i >= 2 {
            // 向前取 数字-数字 形态
            let mut j = i;
            while j > 0 && (bytes[j - 1].is_ascii_digit() || bytes[j - 1] == '-') {
                j -= 1;
            }
            let tag: String = bytes[j..=i].iter().collect();
            if tag.chars().any(|c| c.is_ascii_digit()) && tag.len() >= 3 {
                return Some(tag);
            }
        }
    }
    None
}

fn is_table_header(text: &str) -> bool {
    let t = normalize(text);
    t.contains("层高表")
        || t.contains("标高一览")
        || t.contains("标高表")
        || t.contains("楼层表")
        || ((t.contains("层号") || t.contains("楼层"))
            && (t.contains("标高") || t.contains("层高")))
}

/// 单条文字解析（层高/标高关键词式）。表格行式见
/// [`parse_storey_height_table`]（需表头上下文）。
pub fn parse_storey_heights_from_text(text: &str) -> Vec<StoreyHeightEntry> {
    let t = normalize(text);
    let mut out: Vec<StoreyHeightEntry> = Vec::new();
    // 层高关键词（「层高表」是表头不解析数值，避免把表内首行误挂）
    for (pos, _) in t.match_indices("层高") {
        if t[pos..].starts_with("层高表") {
            continue;
        }
        let Some((end, raw)) = value_after(&t, pos + "层高".len()) else {
            continue;
        };
        let height = to_meters(&t, end, raw, true);
        if !plausible_height_m(height) {
            continue;
        }
        let (from, to) = match floor_before(&t, pos) {
            Some((a, b)) => (Some(a), Some(b)),
            None => (None, None),
        };
        out.push(StoreyHeightEntry {
            floor_from: from,
            floor_to: to,
            height_m: Some(height),
            elevation_m: None,
            height_derived_from_elevation: false,
            source_text: text.trim().to_string(),
            building: building_tag_in_text(text).unwrap_or_default(),
        });
    }
    // 标高关键词（楼面标高/地面标高/标高）
    for (pos, _) in t.match_indices("标高") {
        let Some((end, raw)) = value_after(&t, pos + "标高".len()) else {
            continue;
        };
        let elevation = to_meters(&t, end, raw, false);
        if !plausible_elevation_m(elevation) {
            continue;
        }
        let floor = floor_before(&t, pos).or_else(|| {
            // 室内地面/地面标高±0.000 视为一层楼面
            let before = &t[..pos];
            if (before.contains("室内地面") || before.ends_with("地面")) && elevation == 0.0 {
                Some((1, 1))
            } else {
                None
            }
        });
        let Some((a, b)) = floor else { continue };
        out.push(StoreyHeightEntry {
            floor_from: Some(a),
            floor_to: Some(b),
            height_m: None,
            elevation_m: Some(elevation),
            height_derived_from_elevation: false,
            source_text: text.trim().to_string(),
            building: building_tag_in_text(text).unwrap_or_default(),
        });
    }
    out
}

/// 表格行解析：表头上下文下，一行「六层 23.400 5.500」或
/// 「六至十一层 5.500」。返回条目（标高+层高合并一条）。
fn parse_table_row(text: &str) -> Option<StoreyHeightEntry> {
    let t = normalize(text);
    let mentions = find_floor_mentions(&t);
    let &(m_start, m_end, a, b) = mentions.first()?;
    // 行首须是楼层（容「第」前缀），否则是正文提及不作表格行
    if m_start > '第'.len_utf8() {
        return None;
    }
    let numbers: Vec<(usize, f64)> = scan_numbers(&t[m_end..])
        .into_iter()
        .map(|(_, e, v)| (m_end + e, v))
        .collect();
    if numbers.is_empty() || numbers.len() > 2 {
        return None;
    }
    let (mut height, mut elevation) = (None, None);
    if numbers.len() == 2 {
        // 两数：前标高、后层高（层高表常规列序）
        let elev = to_meters(&t, numbers[0].0, numbers[0].1, false);
        let h = to_meters(&t, numbers[1].0, numbers[1].1, true);
        if plausible_elevation_m(elev) {
            elevation = Some(elev);
        }
        if plausible_height_m(h) {
            height = Some(h);
        }
    } else {
        let h = to_meters(&t, numbers[0].0, numbers[0].1, true);
        if plausible_height_m(h) {
            height = Some(h);
        }
    }
    if height.is_none() && elevation.is_none() {
        return None;
    }
    Some(StoreyHeightEntry {
        floor_from: Some(a),
        floor_to: Some(b),
        height_m: height,
        elevation_m: elevation,
        height_derived_from_elevation: false,
        source_text: text.trim().to_string(),
        building: building_tag_in_text(text).unwrap_or_default(),
    })
}

/// 纯数值单元格（拆分表格的标高/层高格）：整串是一个数值。
fn pure_number_cell(text: &str) -> Option<f64> {
    let t = normalize(text);
    let nums = scan_numbers(&t);
    if nums.len() == 1 && nums[0].0 == 0 && nums[0].1 >= t.len().saturating_sub(2) {
        Some(to_meters(&t, nums[0].1, nums[0].2, true))
    } else {
        None
    }
}

/// 从一组图纸文字解析层高表（app 预填入口）。
///
/// `texts` 应为阅读顺序（cad 侧 `storey_height_texts` 已按
/// 位置排序）；表头上下文在表头后 240 条相关文字内有效。结果去重
/// （同区间同层高同标高只留首条），并以相邻层标高差补齐
/// 缺失层高（明示 `height_derived_from_elevation`）。
pub fn parse_storey_height_table(texts: &[String]) -> Vec<StoreyHeightEntry> {
    let mut out: Vec<StoreyHeightEntry> = Vec::new();
    let mut header_ttl = 0usize;
    let mut current_building = String::new();
    let mut i = 0;
    while i < texts.len() {
        let text = &texts[i];
        if is_table_header(text) {
            header_ttl = 240;
            if let Some(b) = building_tag_in_text(text) {
                current_building = b;
            }
        } else if header_ttl == 0 {
            if let Some(b) = building_tag_in_text(text) {
                // 表名行（如「1-1#栋标高一览表」前一行楼栋名）先记下
                current_building = b;
            }
        }
        let mut keyword_entries = parse_storey_heights_from_text(text);
        if !keyword_entries.is_empty() {
            for e in keyword_entries.iter_mut() {
                if e.building.is_empty() {
                    e.building = current_building.clone();
                }
            }
            out.extend(keyword_entries);
            i += 1;
            header_ttl = header_ttl.saturating_sub(1);
            continue;
        }
        if header_ttl > 0 {
            if let Some(mut entry) = parse_table_row(text) {
                if entry.building.is_empty() {
                    entry.building = current_building.clone();
                }
                out.push(entry);
                i += 1;
                header_ttl -= 1;
                continue;
            }
            // 拆分单元格：楼层格 + 数值格(+数值格)
            let t = normalize(text);
            let mentions = find_floor_mentions(&t);
            if mentions.len() == 1 && mentions[0].0 <= '第'.len_utf8() {
                let (_, _, a, b) = mentions[0];
                let mut cells: Vec<f64> = Vec::new();
                let mut j = i + 1;
                while j < texts.len() && cells.len() < 2 {
                    match pure_number_cell(&texts[j]) {
                        Some(v) => {
                            cells.push(v);
                            j += 1;
                        }
                        None => break,
                    }
                }
                if !cells.is_empty() {
                    let (mut height, mut elevation) = (None, None);
                    if cells.len() == 2 {
                        if plausible_elevation_m(cells[0]) {
                            elevation = Some(cells[0]);
                        }
                        if plausible_height_m(cells[1]) {
                            height = Some(cells[1]);
                        }
                    } else if plausible_height_m(cells[0]) {
                        height = Some(cells[0]);
                    }
                    if height.is_some() || elevation.is_some() {
                        out.push(StoreyHeightEntry {
                            floor_from: Some(a),
                            floor_to: Some(b),
                            height_m: height,
                            elevation_m: elevation,
                            height_derived_from_elevation: false,
                            source_text: texts[i..j].join(" "),
                            building: current_building.clone(),
                        });
                        header_ttl = header_ttl.saturating_sub(j - i);
                        i = j;
                        continue;
                    }
                }
            }
        }
        header_ttl = header_ttl.saturating_sub(1);
        i += 1;
    }

    // 同区间合并：完全相同的重复条目（同表在多幅重复出现）只留
    // 一条；层高与标高来自不同文字时并成一条；同区间冲突值
    // （如两栋塔楼层高不同）各保留一条供核对，不擅自取舍
    let mut merged: Vec<StoreyHeightEntry> = Vec::new();
    for entry in out {
        let identical = merged.iter().any(|e| {
            e.floor_from == entry.floor_from
                && e.floor_to == entry.floor_to
                && e.height_m == entry.height_m
                && e.elevation_m == entry.elevation_m
                && e.building == entry.building
        });
        if identical {
            continue;
        }
        // 并入同区间且不冲突的已有条目（补齐缺失的层高/标高）
        let mut absorbed = false;
        for existing in merged.iter_mut().filter(|e| {
            e.floor_from == entry.floor_from
                && e.floor_to == entry.floor_to
                && e.building == entry.building
        }) {
            let height_conflict = matches!(
                (existing.height_m, entry.height_m),
                (Some(a), Some(b)) if (a - b).abs() > 0.001
            );
            let elev_conflict = matches!(
                (existing.elevation_m, entry.elevation_m),
                (Some(a), Some(b)) if (a - b).abs() > 0.001
            );
            if !height_conflict && !elev_conflict {
                if existing.height_m.is_none() {
                    existing.height_m = entry.height_m;
                }
                if existing.elevation_m.is_none() {
                    existing.elevation_m = entry.elevation_m;
                }
                absorbed = true;
                break;
            }
        }
        if !absorbed {
            merged.push(entry);
        }
    }

    // 标高差推导层高：单层条目有标高、无层高，且上一层标高已知
    let elevations: Vec<(i32, f64)> = merged
        .iter()
        .filter_map(|e| match (e.floor_from, e.floor_to, e.elevation_m) {
            (Some(a), Some(b), Some(el)) if a == b => Some((a, el)),
            _ => None,
        })
        .collect();
    for entry in merged.iter_mut() {
        if entry.height_m.is_some() {
            continue;
        }
        let (Some(a), Some(b), Some(el)) = (entry.floor_from, entry.floor_to, entry.elevation_m)
        else {
            continue;
        };
        if a != b {
            continue;
        }
        if let Some((_, next_el)) = elevations.iter().find(|(f, _)| *f == a + 1) {
            let h = next_el - el;
            if plausible_height_m(h) {
                entry.height_m = Some((h * 1000.0).round() / 1000.0);
                entry.height_derived_from_elevation = true;
            }
        }
    }
    merged
}

/// 某层层高预填值：覆盖该层且有层高的条目中取区间最窄者
/// （单层 > 区间 > 通用），同宽取先出现者。无则 None。
pub fn storey_height_for_floor(entries: &[StoreyHeightEntry], floor: i32) -> Option<f64> {
    entries
        .iter()
        .filter(|e| e.covers_floor(floor) && e.height_m.is_some())
        .min_by_key(|e| e.range_width())
        .and_then(|e| e.height_m)
}

/// 某层全部候选层高（去重、按出现顺序）：多栋塔楼层高不同
/// 时同一层会有多个候选（如真图 18 层 3.7m 与 5.5m 并存），
/// app 应提示用户按栋选择，不要只取 [`storey_height_for_floor`]
/// 的首个。单候选时可直接预填。
pub fn storey_height_candidates_for_floor(entries: &[StoreyHeightEntry], floor: i32) -> Vec<f64> {
    let mut out: Vec<f64> = Vec::new();
    // 区间越窄越优先展示（单层明示在前、通用兜底在后）
    let mut covering: Vec<&StoreyHeightEntry> = entries
        .iter()
        .filter(|e| e.covers_floor(floor) && e.height_m.is_some())
        .collect();
    covering.sort_by_key(|e| e.range_width());
    for e in covering {
        let h = e.height_m.unwrap();
        if !out.iter().any(|v| (v - h).abs() < 0.001) {
            out.push(h);
        }
    }
    out
}

/// 按楼层标签预填（「六层」「6F」「地下一层」）；标签识别不出
/// 时只用通用条目兜底。
pub fn storey_height_for_floor_label(
    entries: &[StoreyHeightEntry],
    floor_label: &str,
) -> Option<f64> {
    match parse_floor_label(floor_label) {
        Some(floor) => storey_height_for_floor(entries, floor),
        None => entries
            .iter()
            .find(|e| e.floor_from.is_none() && e.height_m.is_some())
            .and_then(|e| e.height_m),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn range_storey_height_chinese_and_arabic() {
        // 任务样例：六至十一层层高5.5m
        let entries = parse_storey_height_table(&texts(&["六至十一层层高5.5m"]));
        assert_eq!(entries.len(), 1, "{entries:?}");
        assert_eq!(entries[0].floor_from, Some(6));
        assert_eq!(entries[0].floor_to, Some(11));
        assert_eq!(entries[0].height_m, Some(5.5));
        assert_eq!(entries[0].floor_label(), "六至十一层");
        assert_eq!(storey_height_for_floor(&entries, 8), Some(5.5));
        assert_eq!(storey_height_for_floor(&entries, 5), None);

        for (text, from, to, h) in [
            ("6~11层层高 5500mm", 6, 11, 5.5),
            ("六层至十一层，层高5.5米", 6, 11, 5.5),
            ("第2层层高：3.6m", 2, 2, 3.6),
            ("一层层高4.2m", 1, 1, 4.2),
            ("地下一层层高3.9m", -1, -1, 3.9),
            ("6F层高5.5m", 6, 6, 5.5),
            ("二十三层层高3.0m", 23, 23, 3.0),
        ] {
            let entries = parse_storey_height_table(&texts(&[text]));
            assert_eq!(entries.len(), 1, "{text}: {entries:?}");
            assert_eq!(
                (
                    entries[0].floor_from,
                    entries[0].floor_to,
                    entries[0].height_m
                ),
                (Some(from), Some(to), Some(h)),
                "{text}"
            );
        }

        // 一行多层各自解析，不串层
        let entries = parse_storey_height_table(&texts(&["一层层高4.2m，二层层高3.6m"]));
        assert_eq!(storey_height_for_floor(&entries, 1), Some(4.2));
        assert_eq!(storey_height_for_floor(&entries, 2), Some(3.6));

        // 标准层通用层高兜底，单层明示优先
        let entries = parse_storey_height_table(&texts(&["标准层层高3.0m", "一层层高4.5m"]));
        assert_eq!(storey_height_for_floor(&entries, 1), Some(4.5));
        assert_eq!(storey_height_for_floor(&entries, 9), Some(3.0));
        assert_eq!(storey_height_for_floor_label(&entries, "九层"), Some(3.0));
        assert_eq!(storey_height_for_floor_label(&entries, "1F"), Some(4.5));
    }

    #[test]
    fn elevation_table_and_derived_height() {
        // 标高差推导：一层±0.000、二层4.500 → 一层层高4.5（推导明示）
        let entries = parse_storey_height_table(&texts(&[
            "室内地面标高±0.000",
            "二层楼面标高4.500m",
            "三层楼面标高8.100m",
        ]));
        assert_eq!(
            storey_height_for_floor(&entries, 1),
            Some(4.5),
            "{entries:?}"
        );
        assert_eq!(storey_height_for_floor(&entries, 2), Some(3.6));
        let first = entries.iter().find(|e| e.floor_from == Some(1)).unwrap();
        assert!(first.height_derived_from_elevation);
        assert_eq!(first.elevation_m, Some(0.0));

        // 层高表表格行（表头后）：标高+层高两列
        let entries = parse_storey_height_table(&texts(&[
            "楼层层高表",
            "层号 标高 层高",
            "一层 0.000 4.500",
            "二层 4.500 3.600",
            "六至十一层 23.400 5.500",
        ]));
        assert_eq!(
            storey_height_for_floor(&entries, 1),
            Some(4.5),
            "{entries:?}"
        );
        assert_eq!(storey_height_for_floor(&entries, 8), Some(5.5));
        let six = entries.iter().find(|e| e.floor_from == Some(6)).unwrap();
        assert_eq!(six.elevation_m, Some(23.4));

        // 拆分单元格
        let entries = parse_storey_height_table(&texts(&[
            "层高表",
            "六层",
            "23.400",
            "5.500",
            "七层",
            "28.900",
            "5.500",
        ]));
        assert_eq!(
            storey_height_for_floor(&entries, 6),
            Some(5.5),
            "{entries:?}"
        );
        assert_eq!(storey_height_for_floor(&entries, 7), Some(5.5));
    }

    #[test]
    fn no_false_positives() {
        // 净高/建筑高度/墙高/门高不误入；无表头裸行不解析
        for text in [
            "层净高2.8m",
            "建筑高度55.5m",
            "墙高3.6m",
            "门高2.1m",
            "六层建筑面积1200m2",
            "层高见剖面图",
        ] {
            let entries = parse_storey_height_table(&texts(&[text]));
            assert!(entries.is_empty(), "{text}: {entries:?}");
        }
        // 无表头上下文的裸表格行不解析（防面积/尺寸误读）
        let entries = parse_storey_height_table(&texts(&["六层 23.400 5.500"]));
        assert!(entries.is_empty(), "{entries:?}");
        // 楼层标签解析
        assert_eq!(parse_floor_label("十一层"), Some(11));
        assert_eq!(parse_floor_label("地下一层"), Some(-1));
        assert_eq!(parse_floor_label("首层"), Some(1));
        assert_eq!(parse_floor_label("6F"), Some(6));
        assert_eq!(parse_floor_label("顶层"), None);
        assert_eq!(parse_floor_label("标准层"), None);
        // 两栋塔楼同层层高冲突：候选都返回供 app 提示选择
        let entries = parse_storey_height_table(&texts(&[
            "层高表",
            "18F 84.500 3.700",
            "18F 93.500 5.500",
            "6F 27.500 5.500",
        ]));
        assert_eq!(
            storey_height_candidates_for_floor(&entries, 18),
            vec![3.7, 5.5]
        );
        assert_eq!(storey_height_candidates_for_floor(&entries, 6), vec![5.5]);
    }

    #[test]
    fn beta33_biaogao_yilan_table_and_building_groups() {
        let entries = parse_storey_height_table(&texts(&[
            "1-1#栋标高一览表",
            "楼层",
            "标高",
            "层高",
            "六层",
            "27.500",
            "5.500",
            "1-2#栋标高一览表",
            "楼层",
            "标高",
            "层高",
            "六层",
            "16.500",
            "3.700",
        ]));
        assert!(
            entries
                .iter()
                .any(|e| e.building == "1-1#" && e.height_m == Some(5.5)),
            "{entries:?}"
        );
        assert!(
            entries
                .iter()
                .any(|e| e.building == "1-2#" && e.height_m == Some(3.7)),
            "{entries:?}"
        );
        assert_eq!(
            building_tag_in_text("1-1#六至十二层平面图"),
            Some("1-1#".into())
        );
    }
}

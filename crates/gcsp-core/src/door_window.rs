//! 门窗按规格以樘计量（用户纠正口径）：
//! - 门/窗结算行按规格（宽mm×高mm，如 `900×2100`）分组，每规格一行，
//!   单位「樘」，公式 = 个数（有个数来源量测时引用其 id 保持追溯）；
//! - 洞口面积**只作扣减量测**（供墙体 m³ / 墙面抹灰 m² 公式扣除），
//!   绝不与樘数相加、也不单独生成 m² 结算行；
//! - 宽度取量测/候选尺寸；平面识别无高度时用占位高度参数
//!   （默认门 2.1m、窗 1.5m，可由工程参数「门高」/「窗高」改，
//!   见 [`DoorWindowOptions::from_parameters`]），占位会在行特征中明示待核对；
//! - 门窗编号可推算规格（[`parse_door_window_code`]，如 `M0921` =
//!   门 900×2100、`MC1521` 门连窗按门、`FM0921` 防火门按门），
//!   门窗表文字行由 [`parse_door_window_schedule`] 提取，表内明示
//!   尺寸优先于编号推算（表与编号不一致时以表为准）。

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

/// 全角 ASCII（Ｍ０９２１、９００×２１００）归一为半角，CAD 文字常见。
fn normalize_fullwidth(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '！'..='～' => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
            '　' => ' ',
            _ => c,
        })
        .collect()
}

/// 编号归一（分组/显示用）：去空白、ASCII 大写，如 `fm-0921` → `FM-0921`。
pub(crate) fn normalize_spec_code(code: &str) -> String {
    normalize_fullwidth(code)
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_ascii_uppercase()
}

/// 分组键用编号：再去掉 `-`/`_`，`FM-0921` 与 `FM0921` 视为同一编号。
pub(crate) fn spec_code_key(code: &str) -> String {
    normalize_spec_code(code)
        .chars()
        .filter(|c| *c != '-' && *c != '_')
        .collect()
}

#[derive(Debug, Clone)]
struct FoundCode {
    /// 编号原文归一（M0921/FM-0921→FM0921，门0921→M0921），
    /// beta.34 A5 门窗表按编号匹配用
    code: String,
    /// 类别「门」/「窗」
    category: &'static str,
    width_mm: f64,
    height_mm: f64,
    /// 在（归一后）原文中的字节起止，供门窗表分段找尺寸
    start: usize,
    end: usize,
}

/// 编号前缀 → 类别。约定：`M` 门、`C` 窗，复合前缀以 M/C 结尾
/// （`FM`/`FHM` 防火门、`TLM` 推拉门、`BYC` 百叶窗、`GC` 高窗、
/// `PC` 平开窗、`TC` 推拉窗…）；`MC`/`MLC` 门连窗按**门**计
/// （结算以樘、洞口按整樘宽×高扣，不拆门/窗两行）。
/// 前缀超过 3 个字母或为常见非门窗缩写（AM/PM/CM/MM…）不认，
/// 避免把普通英文词+数字误判为门窗编号。
fn code_prefix_category(prefix: &str) -> Option<&'static str> {
    match prefix {
        "MC" | "MLC" => return Some("门"),
        "AM" | "PM" | "CM" | "MM" | "KM" | "AC" | "DC" => return None,
        _ => {}
    }
    if prefix.is_empty() || prefix.len() > 3 {
        return None;
    }
    if prefix.ends_with('M') {
        Some("门")
    } else if prefix.ends_with('C') {
        Some("窗")
    } else {
        None
    }
}

/// 编号四位数字 = 宽/高各两位分米：`0921` → 900×2100mm。
/// 宽 300~6000、高 300~4500 之外视为非规格编号（如年份/图号）。
fn code_digits_size(digits: &str) -> Option<(f64, f64)> {
    if digits.len() != 4 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let width_mm = digits[..2].parse::<f64>().ok()? * 100.0;
    let height_mm = digits[2..].parse::<f64>().ok()? * 100.0;
    if (300.0..=6000.0).contains(&width_mm) && (300.0..=4500.0).contains(&height_mm) {
        Some((width_mm, height_mm))
    } else {
        None
    }
}

/// 在一段文字中找出全部规格编号（`M0921`、`FM-0921`、`m0921`、
/// `门0921` 等）。序号式编号（`M1`/`C2`）不在此列——它推不出
/// 规格，只能靠门窗表尺寸，见 [`parse_door_window_schedule`]。
fn find_spec_codes(text: &str) -> Vec<FoundCode> {
    let text = normalize_fullwidth(text);
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < chars.len() {
        let (byte, ch) = chars[i];
        // 中文类别直写：门0921 / 窗1515（「门窗」连写不算，避免表头误判）
        if (ch == '门' || ch == '窗')
            && chars.get(i + 1).map(|(_, c)| *c) != Some('门')
            && chars.get(i + 1).map(|(_, c)| *c) != Some('窗')
        {
            let mut j = i + 1;
            if chars
                .get(j)
                .map(|(_, c)| *c)
                .is_some_and(|c| c == '-' || c == '_')
            {
                j += 1;
            }
            let digits: String = chars[j..]
                .iter()
                .take_while(|(_, c)| c.is_ascii_digit())
                .map(|(_, c)| *c)
                .collect();
            if let Some((w, h)) = code_digits_size(&digits) {
                let end = chars
                    .get(j + digits.len())
                    .map(|(b, _)| *b)
                    .unwrap_or(text.len());
                out.push(FoundCode {
                    code: format!("{}{digits}", if ch == '门' { "M" } else { "C" }),
                    category: if ch == '门' { "门" } else { "窗" },
                    width_mm: w,
                    height_mm: h,
                    start: byte,
                    end,
                });
                i = j + digits.len();
                continue;
            }
        }
        if !ch.is_ascii_alphabetic() {
            i += 1;
            continue;
        }
        // 字母段须在词首（前一字符非字母数字），否则是单词中段
        if i > 0 && chars[i - 1].1.is_ascii_alphanumeric() {
            i += 1;
            continue;
        }
        let mut j = i;
        while j < chars.len() && chars[j].1.is_ascii_alphabetic() {
            j += 1;
        }
        let prefix: String = chars[i..j]
            .iter()
            .map(|(_, c)| c.to_ascii_uppercase())
            .collect();
        // 前缀与数字之间允许一个 -/_/空格（FM-0921、M 0921）
        let mut k = j;
        if chars
            .get(k)
            .map(|(_, c)| *c)
            .is_some_and(|c| c == '-' || c == '_' || c == ' ')
        {
            k += 1;
        }
        let digits: String = chars[k..]
            .iter()
            .take_while(|(_, c)| c.is_ascii_digit())
            .map(|(_, c)| *c)
            .collect();
        let found = code_prefix_category(&prefix)
            .and_then(|cat| code_digits_size(&digits).map(|(w, h)| (cat, w, h)));
        match found {
            Some((category, width_mm, height_mm)) => {
                let end = chars
                    .get(k + digits.len())
                    .map(|(b, _)| *b)
                    .unwrap_or(text.len());
                out.push(FoundCode {
                    code: format!("{prefix}{digits}"),
                    category,
                    width_mm,
                    height_mm,
                    start: byte,
                    end,
                });
                i = k + digits.len();
            }
            None => {
                // 跳过整个字母+数字段，避免段内子串二次误判（如 ROOM1234）
                i = if digits.is_empty() {
                    j
                } else {
                    k + digits.len()
                };
            }
        }
    }
    out
}

/// 解析门窗编号 → (类别「门」/「窗」, 宽 mm, 高 mm)。
///
/// 编号约定四位数字为宽/高分米数：`M0921` = 门 900×2100、
/// `M1021` = 门 1000×2100、`C1515` = 窗 1500×1500、
/// `C0915` = 窗 900×1500；`MC1521` 门连窗按门、`FM0921`
/// 防火门按门。大小写、全角、`FM-0921` 分隔符均可，编号嵌在
/// 标注文字中（如「入户门 M1021」）也能提取。序号式编号
/// （`M1`/`C2`）与非门窗文字返回 `None`——规格须查门窗表
/// （[`parse_door_window_schedule`]）。
pub fn parse_door_window_code(code: &str) -> Option<(String, f64, f64)> {
    find_spec_codes(code)
        .into_iter()
        .next()
        .map(|f| (f.category.to_string(), f.width_mm, f.height_mm))
}

/// 尺寸对归一为 mm 并校验范围：两数 ≤10 按米（0.9×2.1）、
/// 均 <400 按厘米（90×210）、其余按 mm（900×2100）。
fn normalize_dimension_pair(w: f64, h: f64) -> Option<(f64, f64)> {
    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return None;
    }
    let (w, h) = if w <= 10.0 && h <= 10.0 {
        (w * 1000.0, h * 1000.0)
    } else if w < 400.0 && h < 400.0 {
        (w * 10.0, h * 10.0)
    } else {
        (w, h)
    };
    if (300.0..=6000.0).contains(&w) && (300.0..=4500.0).contains(&h) {
        Some((w, h))
    } else {
        None
    }
}

/// 扫描文字中的数字（整数/小数/千分位逗号），返回 (起, 止, 值)。
fn scan_numbers(text: &str) -> Vec<(usize, usize, f64)> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < chars.len() {
        if !chars[i].1.is_ascii_digit() {
            i += 1;
            continue;
        }
        let start = chars[i].0;
        let mut s = String::new();
        let mut seen_dot = false;
        while i < chars.len() {
            let c = chars[i].1;
            if c.is_ascii_digit() {
                s.push(c);
                i += 1;
            } else if c == ','
                && chars
                    .get(i + 1)
                    .map(|(_, n)| *n)
                    .is_some_and(|n| n.is_ascii_digit())
                && !seen_dot
            {
                i += 1; // 千分位逗号跳过
            } else if c == '.'
                && !seen_dot
                && chars
                    .get(i + 1)
                    .map(|(_, n)| *n)
                    .is_some_and(|n| n.is_ascii_digit())
            {
                seen_dot = true;
                s.push(c);
                i += 1;
            } else {
                break;
            }
        }
        let end = chars.get(i).map(|(b, _)| *b).unwrap_or(text.len());
        if let Ok(v) = s.parse::<f64>() {
            out.push((start, end, v));
        }
    }
    out
}

/// 在文字中找明示尺寸：`900×2100` / `1500x1500` / `0.9×2.1` /
/// `宽900高2100` 等，归一为 (宽 mm, 高 mm)。
/// 编号自身的数字（紧跟字母，如 M0921 的 0921）不作尺寸起点，
/// 避免 `M0921×2樘` 之类误读；樘数等孤立数字无 × 对不取。
fn find_dimension(text: &str) -> Option<(f64, f64)> {
    let text = normalize_fullwidth(text);
    let numbers = scan_numbers(&text);
    for pair in numbers.windows(2) {
        let (s1, e1, w) = pair[0];
        let (s2, _, h) = pair[1];
        // 尺寸起点数字紧跟字母 = 编号数字段，跳过
        if text[..s1]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_alphabetic())
        {
            continue;
        }
        let between = text[e1..s2].trim();
        if matches!(between, "×" | "x" | "X" | "*" | "✕" | "╳" | "✖")
            && let Some(dim) = normalize_dimension_pair(w, h)
        {
            return Some(dim);
        }
    }
    // 宽/高分写：宽900mm 高2100mm / 洞口宽：900，洞口高：2100
    let after_label = |label: char| -> Option<f64> {
        let pos = text.find(label)? + label.len_utf8();
        numbers
            .iter()
            .find(|(s, _, _)| *s >= pos && *s - pos <= 12)
            .map(|(_, _, v)| *v)
    };
    if let (Some(w), Some(h)) = (after_label('宽'), after_label('高')) {
        return normalize_dimension_pair(w, h);
    }
    None
}

/// 序号式编号（M1/C2/FM1/MC1…）的类别：推不出规格，
/// 仅在门窗表行内与明示尺寸搭配时用。数字段 1~3 位且非
/// 规格编号（4 位已由 [`find_spec_codes`] 处理）。
fn find_serial_code(text: &str) -> Option<(String, &'static str)> {
    let text = normalize_fullwidth(text);
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut i = 0usize;
    while i < chars.len() {
        if !chars[i].1.is_ascii_alphabetic() || (i > 0 && chars[i - 1].1.is_ascii_alphanumeric()) {
            i += 1;
            continue;
        }
        let mut j = i;
        while j < chars.len() && chars[j].1.is_ascii_alphabetic() {
            j += 1;
        }
        let prefix: String = chars[i..j]
            .iter()
            .map(|(_, c)| c.to_ascii_uppercase())
            .collect();
        let mut k = j;
        if chars
            .get(k)
            .map(|(_, c)| *c)
            .is_some_and(|c| c == '-' || c == '_')
        {
            k += 1;
        }
        let digit_len = chars[k..]
            .iter()
            .take_while(|(_, c)| c.is_ascii_digit())
            .count();
        if (1..=3).contains(&digit_len)
            && let Some(cat) = code_prefix_category(&prefix)
        {
            let digits: String = chars[k..k + digit_len].iter().map(|(_, c)| *c).collect();
            return Some((format!("{prefix}{digits}"), cat));
        }
        i = if digit_len > 0 { k + digit_len } else { j };
    }
    None
}

fn find_serial_code_category(text: &str) -> Option<&'static str> {
    find_serial_code(text).map(|(_, c)| c)
}

/// 无编号时由中文类别词判门/窗：「防火门/入户门」→门、「百叶窗」→窗；
/// 「门窗」连写（表头/泛称）类别不明，返回 None 不猜。
fn category_from_chinese(text: &str) -> Option<&'static str> {
    let has_door = text.contains('门');
    let has_window = text.contains('窗');
    match (has_door, has_window) {
        (true, false) => Some("门"),
        (false, true) => Some("窗"),
        _ => None,
    }
}

/// 门窗表一条（beta.34 A5）：带编号，匹配时先按编号精确对，
/// 不再只看门/窗类别把所有有编号的窗套第一条尺寸。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DoorWindowScheduleEntry {
    /// 编号归一（M0921/C1515/FM0921/M1…）；中文类别行无编号为 None
    #[serde(default)]
    pub code: Option<String>,
    /// 类别「门」/「窗」
    pub category: String,
    pub width_mm: f64,
    pub height_mm: f64,
}

/// 从门窗表文字提取规格清单（带编号版，beta.34 A5）。
/// 去重：有编号按编号键（同编号只留首条，表内尺寸优先于编号推算）；
/// 无编号按类别+规格去重。其余提取口径同旧版：
/// - 行内规格编号定类别，表内明示尺寸优先，无明示用编号推算；
/// - 序号编号/中文类别 + 明示尺寸也可提取；只有尺寸无类别不取；
/// - 单元格拆分时编号行向后找最近纯尺寸行配对（遇下一编号即止）；
/// - 一行多编号各自取其后至下一编号前的尺寸。
pub fn parse_door_window_schedule_entries(texts: &[String]) -> Vec<DoorWindowScheduleEntry> {
    let normalized: Vec<String> = texts.iter().map(|t| normalize_fullwidth(t)).collect();
    let codes_per: Vec<Vec<FoundCode>> = normalized.iter().map(|t| find_spec_codes(t)).collect();
    let mut consumed = vec![false; texts.len()];
    let mut out: Vec<DoorWindowScheduleEntry> = Vec::new();
    let push = |code: Option<String>,
                category: &str,
                w: f64,
                h: f64,
                out: &mut Vec<DoorWindowScheduleEntry>| {
        let dup = match &code {
            Some(c) => {
                let key = spec_code_key(c);
                out.iter()
                    .any(|e| e.code.as_deref().is_some_and(|oc| spec_code_key(oc) == key))
            }
            None => out.iter().any(|e| {
                e.code.is_none()
                    && e.category == category
                    && (e.width_mm - w).abs() < 0.5
                    && (e.height_mm - h).abs() < 0.5
            }),
        };
        if !dup {
            out.push(DoorWindowScheduleEntry {
                code,
                category: category.to_string(),
                width_mm: w,
                height_mm: h,
            });
        }
    };
    let lookahead_dim = |from: usize, consumed: &mut [bool]| -> Option<(f64, f64)> {
        for j in (from + 1)..=(from + 3).min(texts.len().saturating_sub(1)) {
            if j >= texts.len() {
                break;
            }
            if !codes_per[j].is_empty() || find_serial_code_category(&normalized[j]).is_some() {
                break;
            }
            if let Some(dim) = find_dimension(&normalized[j]) {
                consumed[j] = true;
                return Some(dim);
            }
        }
        None
    };
    for i in 0..texts.len() {
        if consumed[i] {
            continue;
        }
        let text = &normalized[i];
        let codes = &codes_per[i];
        if !codes.is_empty() {
            for (idx, code) in codes.iter().enumerate() {
                let seg_end = codes.get(idx + 1).map(|c| c.start).unwrap_or(text.len());
                let dim = find_dimension(&text[code.end..seg_end])
                    .or_else(|| {
                        if codes.len() == 1 {
                            find_dimension(&text[..code.start])
                        } else {
                            None
                        }
                    })
                    .or_else(|| {
                        if codes.len() == 1 {
                            lookahead_dim(i, &mut consumed)
                        } else {
                            None
                        }
                    });
                let (w, h) = dim.unwrap_or((code.width_mm, code.height_mm));
                push(Some(code.code.clone()), code.category, w, h, &mut out);
            }
            continue;
        }
        // 无规格编号：序号编号（带编号）或中文类别（无编号）+ 明示尺寸
        let serial = find_serial_code(text);
        let (code, category) = match &serial {
            Some((c, cat)) => (Some(c.clone()), Some(*cat)),
            None => (None, category_from_chinese(text)),
        };
        if let Some(category) = category
            && let Some((w, h)) = find_dimension(text).or_else(|| lookahead_dim(i, &mut consumed))
        {
            push(code, category, w, h, &mut out);
        }
    }
    out
}

/// 旧口径（类别,宽,高）清单：由带编号版投影并按类别+规格去重，
/// 保留兼容既有调用/测试；新匹配请用 entries + matcher。
pub fn parse_door_window_schedule(texts: &[String]) -> Vec<(String, f64, f64)> {
    let mut out: Vec<(String, f64, f64)> = Vec::new();
    for e in parse_door_window_schedule_entries(texts) {
        if !out.iter().any(|(c, w, h)| {
            *c == e.category && (*w - e.width_mm).abs() < 0.5 && (*h - e.height_mm).abs() < 0.5
        }) {
            out.push((e.category, e.width_mm, e.height_mm));
        }
    }
    out
}

/// beta.34 A5 门窗表匹配：
/// - 候选有编号：只按编号键精确匹配（FM-0921≡FM0921），
///   表里无此编号返回 None，绝不回退套同类别第一条；
/// - 候选无编号：按类别+宽度回退——同类别中宽差 ≤150mm
///   （或 ≤宽的 15%）里取最接近者，无接近者返回 None。
pub fn match_door_window_schedule<'a>(
    entries: &'a [DoorWindowScheduleEntry],
    code: Option<&str>,
    category: &str,
    width_mm: Option<f64>,
) -> Option<&'a DoorWindowScheduleEntry> {
    if let Some(code) = code.map(str::trim).filter(|c| !c.is_empty()) {
        let key = spec_code_key(code);
        return entries
            .iter()
            .find(|e| e.code.as_deref().is_some_and(|c| spec_code_key(c) == key));
    }
    let w = width_mm.filter(|v| v.is_finite() && *v > 0.0)?;
    let tol = 150.0f64.max(w * 0.15);
    entries
        .iter()
        .filter(|e| e.category == category && (e.width_mm - w).abs() <= tol)
        .min_by(|a, b| {
            (a.width_mm - w)
                .abs()
                .partial_cmp(&(b.width_mm - w).abs())
                .unwrap_or(std::cmp::Ordering::Equal)
        })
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
    /// 门窗编号（如 `M0921`/`FM0921`/`C1515`，来自图纸标注或门窗表）；
    /// 显示在行名中并参与分组（同规格不同编号分行，如普通门与防火门）。
    /// `height_m` 为 None 时先按编号推算高度（非占位），无编号才用占位参数。
    /// 旧数据无此字段默认 None。
    #[serde(default)]
    pub spec_code: Option<String>,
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
            spec_code: None,
        }
    }

    pub fn with_spec_code(mut self, spec_code: impl Into<String>) -> Self {
        let code = normalize_spec_code(&spec_code.into());
        self.spec_code = if code.is_empty() { None } else { Some(code) };
        self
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
    /// 门窗编号（如 `M0921`）；无编号为 None。旧数据默认 None。
    #[serde(default)]
    pub spec_code: Option<String>,
    /// 如「门 900×2100」；有编号时「门 M0921 900×2100」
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
            note.push_str(
                "；待补参数：高度为占位参数（无编号/门窗表尺寸），请按门窗表核对后改规格",
            );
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

/// 按规格分组：同类别+同编号+同规格（+同楼层，若 group_by_floor）
/// 合并为一行，个数相加；同规格不同编号（如 M0921 与 FM0921）
/// 分行结算。高度缺失时先按编号推算（非占位），无编号才用占位
/// 参数并在特征/备注标「待补参数」。结果按类别、宽、高、编号、
/// 楼层排序，顺序稳定可审计。
pub fn group_door_window_specs(
    inputs: &[DoorWindowInput],
    opts: &DoorWindowOptions,
) -> Result<Vec<DoorWindowSpecGroup>, String> {
    // 键: (类别, 宽mm, 高mm, 编号键, 楼层)
    type Key = (DoorWindowKind, u32, u32, String, String);
    struct Acc {
        count: u32,
        formula_terms: Vec<String>,
        opening_area_m2: f64,
        opening_terms: Vec<String>,
        height_is_placeholder: bool,
        spec_code: Option<String>,
        code_mismatch: bool,
        /// 归并前原宽（mm，去重）：与规格宽不同时特征保留原宽
        original_widths_mm: Vec<i64>,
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
        let spec_code = input
            .spec_code
            .as_deref()
            .map(normalize_spec_code)
            .filter(|c| !c.is_empty());
        let code_parsed = spec_code.as_deref().and_then(parse_door_window_code);
        let (height_m, placeholder) = match input.height_m {
            Some(h) if h.is_finite() && h > 0.0 && h <= 10.0 => (h, false),
            Some(h) => {
                return Err(format!(
                    "第{}条{}输入高度无效（{h}m），须为 0~10m",
                    i + 1,
                    input.kind.label()
                ));
            }
            // 无实测高：编号推算高优先（图纸依据，非占位），无编号才占位
            None => match &code_parsed {
                Some((_, _, h_mm)) => (h_mm / 1000.0, false),
                None => (opts.placeholder_height_m(input.kind), true),
            },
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
        let code_key = spec_code.as_deref().map(spec_code_key).unwrap_or_default();
        let acc = map
            .entry((input.kind, spec.width_mm, spec.height_mm, code_key, floor))
            .or_insert_with(|| Acc {
                count: 0,
                formula_terms: Vec::new(),
                opening_area_m2: 0.0,
                opening_terms: Vec::new(),
                height_is_placeholder: false,
                spec_code: None,
                code_mismatch: false,
                original_widths_mm: Vec::new(),
                source_ids: Vec::new(),
                source_labels: Vec::new(),
            });
        acc.count += input.count;
        let raw_width_mm = (input.width_m * 1000.0).round() as i64;
        if !acc.original_widths_mm.contains(&raw_width_mm) {
            acc.original_widths_mm.push(raw_width_mm);
            acc.original_widths_mm.sort_unstable();
        }
        acc.height_is_placeholder |= placeholder;
        if acc.spec_code.is_none() {
            acc.spec_code = spec_code.clone();
        }
        // 编号推算与实测/表内规格或类别不一致：不擅自改规格，特征中明示待核对
        if let Some((category, w_mm, h_mm)) = &code_parsed {
            let kind_mismatch = matches!(
                (input.kind, category.as_str()),
                (DoorWindowKind::Door, "窗") | (DoorWindowKind::Window, "门")
            );
            if kind_mismatch
                || (spec.width_mm as f64 - w_mm).abs() > opts.width_round_mm.max(1) as f64
                || (spec.height_mm as f64 - h_mm).abs() > opts.height_round_mm.max(1) as f64
            {
                acc.code_mismatch = true;
            }
        }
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
        .map(|((kind, width_mm, height_mm, _code_key, floor), acc)| {
            let spec = DoorWindowSpec {
                width_mm,
                height_mm,
            };
            let name = match &acc.spec_code {
                Some(code) => format!("{} {} {}", kind.label(), code, spec.label()),
                None => format!("{} {}", kind.label(), spec.label()),
            };
            let mut feature = match &acc.spec_code {
                Some(code) => format!("编号{code}，"),
                None => String::new(),
            };
            feature.push_str(&format!(
                "规格{}mm（宽×高），按樘计量；单樘洞口面积{:.3}m²仅作墙体/抹灰扣减，不计入工程量",
                spec.label(),
                spec.opening_area_m2()
            ));
            if acc.code_mismatch {
                feature.push_str("；编号推算与本行规格/类别不一致，请按门窗表核对（表内尺寸优先）");
            }
            // 规格宽模数归并备注原宽（如原宽731mm归并750mm）
            let merged_originals: Vec<String> = acc
                .original_widths_mm
                .iter()
                .filter(|w| **w != width_mm as i64)
                .map(|w| format!("{w}mm"))
                .collect();
            if !merged_originals.is_empty() {
                feature.push_str(&format!(
                    "；规格宽按{}mm模数归并：原宽{}归并{}mm，请按门窗表核对",
                    opts.width_round_mm.max(1),
                    merged_originals.join("、"),
                    width_mm
                ));
            }
            if acc.height_is_placeholder {
                feature.push_str(&format!(
                    "；待补参数：高度{}mm为占位参数，请按门窗表核对",
                    spec.height_mm
                ));
            }
            DoorWindowSpecGroup {
                kind,
                spec,
                spec_code: acc.spec_code.clone(),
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
    fn width_snap_50mm_original_width_in_feature() {
        // 731→750、975/981→1000（50mm 模数），原宽留特征备注
        let inputs = vec![
            DoorWindowInput::new(DoorWindowKind::Door, 0.731).with_height(2.1),
            DoorWindowInput::new(DoorWindowKind::Window, 0.975).with_height(1.5),
            DoorWindowInput::new(DoorWindowKind::Window, 0.981).with_height(1.5),
        ];
        let groups = group_door_window_specs(&inputs, &DoorWindowOptions::default()).unwrap();
        assert_eq!(groups.len(), 2, "{groups:?}");
        let door = groups.iter().find(|g| g.name == "门 750×2100").unwrap();
        assert!(
            door.item_feature.contains("原宽731mm归并750mm"),
            "{}",
            door.item_feature
        );
        let window = groups.iter().find(|g| g.name == "窗 1000×1500").unwrap();
        assert_eq!(window.count, 2);
        assert!(
            window.item_feature.contains("原宽975mm、981mm归并1000mm"),
            "{}",
            window.item_feature
        );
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

    #[test]
    fn parse_code_variants() {
        let cases = [
            ("M0921", "门", 900.0, 2100.0),
            ("C1515", "窗", 1500.0, 1500.0),
            ("M1021", "门", 1000.0, 2100.0),
            ("MC1521", "门", 1500.0, 2100.0), // 门连窗按门
            ("FM0921", "门", 900.0, 2100.0),  // 防火门按门
            ("C0915", "窗", 900.0, 1500.0),
            ("fm-1021", "门", 1000.0, 2100.0),
            ("入户门 M1021", "门", 1000.0, 2100.0),
            ("Ｍ０９２１", "门", 900.0, 2100.0), // 全角
            ("BYC0612", "窗", 600.0, 1200.0),
        ];
        for (code, cat, w, h) in cases {
            assert_eq!(
                parse_door_window_code(code),
                Some((cat.to_string(), w, h)),
                "{code}"
            );
        }
        // 序号编号/非门窗文字推不出规格
        for code in ["M1", "C2", "FM1", "WALL", "C30混凝土", "M0000", ""] {
            assert_eq!(parse_door_window_code(code), None, "{code}");
        }
    }

    #[test]
    fn parse_schedule_table_size_wins() {
        let texts: Vec<String> = [
            "门窗表",
            "编号 洞口尺寸 樘数",
            "M0921 900×2100",
            "C1515 1500x1500 樘数3",
            "M1021 1000×2100 2樘",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(
            parse_door_window_schedule(&texts),
            vec![
                ("门".to_string(), 900.0, 2100.0),
                ("窗".to_string(), 1500.0, 1500.0),
                ("门".to_string(), 1000.0, 2100.0),
            ]
        );
        // 表内尺寸覆盖编号推算（M0921 编号推 900，表写 1000 以表为准）
        let texts = vec!["M0921 1000×2100".to_string()];
        assert_eq!(
            parse_door_window_schedule(&texts),
            vec![("门".to_string(), 1000.0, 2100.0)]
        );
        // 无表内尺寸用编号推算；重复行去重
        let texts: Vec<String> = ["MC1521", "FM0921", "C0915", "FM0921"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(
            parse_door_window_schedule(&texts),
            vec![
                ("门".to_string(), 1500.0, 2100.0),
                ("门".to_string(), 900.0, 2100.0),
                ("窗".to_string(), 900.0, 1500.0),
            ]
        );
        // 单元格拆分：编号 / 类型 / 尺寸 / 樘数 各为一个文字实体
        let texts: Vec<String> = [
            "M0921",
            "木门",
            "1000×2100",
            "3",
            "C1515",
            "铝合金窗",
            "1500×1500",
            "2",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(
            parse_door_window_schedule(&texts),
            vec![
                ("门".to_string(), 1000.0, 2100.0),
                ("窗".to_string(), 1500.0, 1500.0),
            ],
            "拆分单元格应配对且表尺寸优先"
        );
        // 序号编号/中文类别靠表内尺寸；米制与宽高分写
        let texts: Vec<String> = [
            "M1 1.0×2.1",
            "C2 宽1800mm 高1500mm",
            "入户门 1200×2100",
            "客厅 3600×4500", // 无编号无类别，不误入
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(
            parse_door_window_schedule(&texts),
            vec![
                ("门".to_string(), 1000.0, 2100.0),
                ("窗".to_string(), 1800.0, 1500.0),
                ("门".to_string(), 1200.0, 2100.0),
            ]
        );
    }

    #[test]
    fn spec_code_in_group_name_and_height_from_code() {
        let inputs = vec![
            // 无实测高：按编号 M0924 推高 2400（非占位 2100）
            DoorWindowInput::new(DoorWindowKind::Door, 0.9).with_spec_code("M0924"),
            // 同规格不同编号（防火门）分行
            DoorWindowInput::new(DoorWindowKind::Door, 0.9).with_spec_code("FM0921"),
            DoorWindowInput::new(DoorWindowKind::Door, 0.9).with_spec_code("M0921"),
            DoorWindowInput::new(DoorWindowKind::Window, 1.5).with_spec_code("C1515"),
        ];
        let groups = group_door_window_specs(&inputs, &DoorWindowOptions::default()).unwrap();
        assert_eq!(groups.len(), 4, "{groups:?}");
        let m0924 = groups
            .iter()
            .find(|g| g.name == "门 M0924 900×2400")
            .unwrap();
        assert_eq!(m0924.spec_code.as_deref(), Some("M0924"));
        assert!(!m0924.height_is_placeholder, "编号推高非占位");
        assert!(m0924.item_feature.contains("编号M0924"));
        assert!(groups.iter().any(|g| g.name == "门 FM0921 900×2100"));
        assert!(groups.iter().any(|g| g.name == "门 M0921 900×2100"));
        assert!(groups.iter().any(|g| g.name == "窗 C1515 1500×1500"));
        // 无编号且无高度：占位并标待补参数
        let groups = group_door_window_specs(
            &[DoorWindowInput::new(DoorWindowKind::Door, 0.9)],
            &DoorWindowOptions::default(),
        )
        .unwrap();
        assert!(groups[0].height_is_placeholder);
        assert!(groups[0].item_feature.contains("待补参数"));
        let rows = build_door_window_rows(
            2,
            &[DoorWindowInput::new(DoorWindowKind::Door, 0.9)],
            &DoorWindowOptions::default(),
        )
        .unwrap();
        assert!(rows[0].note.contains("待补参数"), "{}", rows[0].note);
    }
    #[test]
    fn beta34_schedule_match_by_code_not_first_of_category() {
        let texts: Vec<String> = [
            "C1515 1500×1500",
            "C0915 900×1800",
            "M0921 900×2100",
            "M1 1000×2400",
            "入户门 1200×2100",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let entries = parse_door_window_schedule_entries(&texts);
        assert_eq!(entries.len(), 5, "{entries:?}");
        assert_eq!(entries[1].code.as_deref(), Some("C0915"));
        // 有编号的窗按编号取自己的尺寸，不套第一条窗 1500×1500
        let m = match_door_window_schedule(&entries, Some("C0915"), "窗", Some(900.0)).unwrap();
        assert_eq!((m.width_mm, m.height_mm), (900.0, 1800.0));
        // 分隔符/大小写等价
        assert!(match_door_window_schedule(&entries, Some("c-0915"), "窗", None).is_some());
        // 序号编号同样按编号
        let m = match_door_window_schedule(&entries, Some("M1"), "门", None).unwrap();
        assert_eq!(m.height_mm, 2400.0);
        // 有编号但表里没有：不回退第一条
        assert!(match_door_window_schedule(&entries, Some("C1815"), "窗", Some(1800.0)).is_none());
        // 无编号按类别+宽度回退取最接近
        let m = match_door_window_schedule(&entries, None, "窗", Some(920.0)).unwrap();
        assert_eq!(m.code.as_deref(), Some("C0915"));
        // 无编号且宽度差太远不乱套
        assert!(match_door_window_schedule(&entries, None, "窗", Some(3000.0)).is_none());
        // 类别不符不套
        assert!(
            match_door_window_schedule(&entries, None, "门", Some(1500.0)).is_none()
                || match_door_window_schedule(&entries, None, "门", Some(1500.0))
                    .unwrap()
                    .category
                    == "门"
        );
    }
}

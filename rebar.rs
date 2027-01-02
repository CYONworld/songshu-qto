//! 平法标注解析 lite：从图纸文字（CadTextItem）里识别钢筋/构件标注，
//! 如 `KL1(2) 300×600`、`2Φ25`、`Φ8@100/200(2)`、`G4Φ12`、`4C25`。
//!
//! 只解析标注本身（根数/直径/间距/截面/跨数），不推算长度：
//! 单根长度、搭接、锚固、加密区范围等都需结合构件几何人工确认，
//! 每条标注的 note 都会说明这一点。手写扫描解析，不引入 regex 依赖。

use crate::CadTextItem;

/// 标注类别：纵筋 / 箍筋（含分布筋等间距筋）/ 构件截面 / 其他钢筋相关文字
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RebarKind {
    Longitudinal,
    Stirrup,
    MemberSection,
    Other,
}

/// 一条平法标注。raw 为命中的标注片段（已归一化：%%C→Φ、全角→半角等），
/// layer/x/y 来自来源文字的图层与插入点，便于反向定位到图纸位置。
#[derive(Debug, Clone)]
pub struct RebarAnnotation {
    pub raw: String,
    pub layer: String,
    pub x: f64,
    pub y: f64,
    pub kind: RebarKind,
    /// 根数（纵筋 2Φ25 的 2；箍筋 Φ8@100/200(2) 的肢数不放这里，见 note/raw）
    pub count: Option<u32>,
    pub diameter_mm: Option<f64>,
    /// 箍筋间距 (加密区间距, 非加密区间距)；只有一种间距时第二项为 None
    pub spacing_mm: Option<(f64, Option<f64>)>,
    /// 构件编号，如 "KL1"、"KZ1"（不含跨数括号）
    pub member: Option<String>,
    /// 截面 (宽 b, 高 h) mm
    pub section_mm: Option<(f64, f64)>,
    /// 跨数，KL1(2) 的 2
    pub spans: Option<u32>,
    /// 置信度 0..=1：完整标注高，仅直径/仅构件编号低
    pub confidence: f64,
    pub note: String,
}

/// beta.30 B8 平法结果分组键+标题：类别+图层+构件+尺寸。
pub fn rebar_group_key_title(a: &RebarAnnotation) -> (String, String) {
    let (order, cat) = match a.kind {
        RebarKind::Longitudinal => (0, "纵筋"),
        RebarKind::Stirrup => (1, "箍筋"),
        RebarKind::MemberSection => (2, "构件截面"),
        RebarKind::Other => (3, "其他标注"),
    };
    let mut size = String::new();
    if let Some(m) = &a.member {
        size.push_str(m);
        size.push(' ');
    }
    if let Some((b, h)) = a.section_mm {
        size.push_str(&format!("{}×{} ", b.round() as i64, h.round() as i64));
    }
    if let Some(n) = a.count {
        size.push_str(&format!("{n}根"));
    }
    if let Some(d) = a.diameter_mm {
        size.push_str(&format!("Φ{}", d.round() as i64));
    }
    if let Some((d1, d2)) = a.spacing_mm {
        size.push_str(&format!("@{}", d1.round() as i64));
        if let Some(d2) = d2 {
            size.push_str(&format!("/{}", d2.round() as i64));
        }
    }
    let size = size.trim().to_string();
    let size = if size.is_empty() { a.raw.clone() } else { size };
    (
        format!("{order}|{cat}|{}|{size}", a.layer),
        format!("{cat}·[{}]·{size}", a.layer),
    )
}

/// 钢筋理论重量 kg/m = 0.00617·d²（d 为直径 mm）。直径非正/非有限时返回 0。
pub fn rebar_unit_weight_kg_per_m(diameter_mm: f64) -> f64 {
    if !diameter_mm.is_finite() || diameter_mm <= 0.0 {
        return 0.0;
    }
    0.00617 * diameter_mm * diameter_mm
}

// ---------- 文本归一化 ----------

/// 归一化：全角→半角、Φ 变体（φ/Ф/∅/⌀/%%C/%%c）→Φ、× 变体→×、
/// ASCII 字母大写、DXF \U+XXXX 转义解码、HRB400 等牌号 token 抹掉（不干扰直径识别）。
fn normalize(text: &str) -> Vec<char> {
    let src: Vec<char> = text.chars().collect();
    let mut out: Vec<char> = Vec::with_capacity(src.len());
    let mut i = 0usize;
    while i < src.len() {
        let c = src[i];
        // DXF %%C/%%c 直径符号、%%D 度、%%P ±、%%% %
        if c == '%' && i + 2 < src.len() && src[i + 1] == '%' {
            match src[i + 2] {
                'C' | 'c' => {
                    out.push('Φ');
                    i += 3;
                    continue;
                }
                'D' | 'd' => {
                    out.push('°');
                    i += 3;
                    continue;
                }
                'P' | 'p' => {
                    out.push('±');
                    i += 3;
                    continue;
                }
                '%' => {
                    out.push('%');
                    i += 3;
                    continue;
                }
                _ => {}
            }
        }
        // DXF \U+XXXX Unicode 转义
        if c == '\\'
            && i + 6 < src.len()
            && (src[i + 1] == 'U' || src[i + 1] == 'u')
            && src[i + 2] == '+'
            && src[i + 3..i + 7].iter().all(|h| h.is_ascii_hexdigit())
        {
            let hex: String = src[i + 3..i + 7].iter().collect();
            if let Some(ch) = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                out.push(ch);
                i += 7;
                continue;
            }
        }
        let mapped = match c {
            'Φ' | 'φ' | 'ϕ' | 'Ф' | 'ф' | '∅' | '⌀' => 'Φ',
            '×' | '✕' | '✖' | '╳' => '×',
            '＠' => '@',
            '（' => '(',
            '）' => ')',
            '／' => '/',
            '；' => ';',
            '：' => ':',
            '，' => ',',
            '　' => ' ',
            '０'..='９' => char::from_u32(c as u32 - '０' as u32 + '0' as u32).unwrap(),
            'Ａ'..='Ｚ' => char::from_u32(c as u32 - 'Ａ' as u32 + 'A' as u32).unwrap(),
            'ａ'..='ｚ' => char::from_u32(c as u32 - 'ａ' as u32 + 'A' as u32).unwrap(),
            _ if c.is_ascii_alphabetic() => c.to_ascii_uppercase(),
            _ => c,
        };
        out.push(mapped);
        i += 1;
    }
    // 数字间的 x/X/* 视为截面乘号（300x600 / 300*600）
    for j in 1..out.len().saturating_sub(1) {
        if (out[j] == 'X' || out[j] == '*')
            && out[j - 1].is_ascii_digit()
            && out[j + 1].is_ascii_digit()
        {
            out[j] = '×';
        }
    }
    // 抹掉钢筋牌号 token（HRB400/HPB300/HRBF400/CRB550 等），避免牌号数字被误读；
    // 替换为空格保持位置大致对应。注意 4C25 的 C 是等级符号，不在此列。
    let mut j = 0usize;
    while j < out.len() {
        let rest: String = out[j..].iter().take(4).collect();
        let grade_len = if rest.starts_with("HRBF") {
            4
        } else if rest.starts_with("HRB") || rest.starts_with("HPB") || rest.starts_with("CRB") {
            3
        } else {
            0
        };
        if grade_len > 0 {
            let mut k = j + grade_len;
            let mut digits = 0usize;
            while k < out.len() && out[k].is_ascii_digit() {
                k += 1;
                digits += 1;
            }
            if digits >= 3 {
                for slot in out.iter_mut().take(k).skip(j) {
                    *slot = ' ';
                }
                j = k;
                continue;
            }
        }
        j += 1;
    }
    out
}

// ---------- 扫描辅助 ----------

fn skip_spaces(cs: &[char], mut i: usize) -> usize {
    while i < cs.len() && (cs[i] == ' ' || cs[i] == '\t' || cs[i] == '\n' || cs[i] == '\r') {
        i += 1;
    }
    i
}

/// 在 i 处读一个数（整数或小数），返回 (值, 结束下标)；无数字返回 None
fn parse_number(cs: &[char], i: usize) -> Option<(f64, usize)> {
    let start = i;
    let mut j = i;
    while j < cs.len() && cs[j].is_ascii_digit() {
        j += 1;
    }
    if j == start {
        return None;
    }
    if j < cs.len() && cs[j] == '.' && j + 1 < cs.len() && cs[j + 1].is_ascii_digit() {
        j += 1;
        while j < cs.len() && cs[j].is_ascii_digit() {
            j += 1;
        }
    }
    let s: String = cs[start..j].iter().collect();
    s.parse::<f64>().ok().map(|v| (v, j))
}

/// 前一字符是否字母/数字（命中点在词中间时不算独立标注）
fn prev_is_alnum(cs: &[char], i: usize) -> bool {
    i > 0 && cs[i - 1].is_ascii_alphanumeric()
}

fn diameter_plausible(d: f64) -> bool {
    (5.0..=50.0).contains(&d)
}
fn spacing_plausible(s: f64) -> bool {
    (25.0..=1000.0).contains(&s)
}

struct Hit {
    end: usize,
    kind: RebarKind,
    count: Option<u32>,
    diameter_mm: Option<f64>,
    spacing_mm: Option<(f64, Option<f64>)>,
    member: Option<String>,
    section_mm: Option<(f64, f64)>,
    spans: Option<u32>,
    confidence: f64,
    note: String,
}

impl Hit {
    fn blank(kind: RebarKind, end: usize) -> Self {
        Self {
            end,
            kind,
            count: None,
            diameter_mm: None,
            spacing_mm: None,
            member: None,
            section_mm: None,
            spans: None,
            confidence: 0.5,
            note: String::new(),
        }
    }
}

/// 构件编号：KL1(2) 300×600 / KZ1 600x600 / L1(3) 250×500。
/// 单字母代码（L/Z）必须带跨数或截面才认，避免普通编号误报；
/// 多字母代码（KL/KZ…）带编号即可认（截面缺失时置信度低）。
fn try_member(cs: &[char], i: usize) -> Option<Hit> {
    if prev_is_alnum(cs, i) || !cs[i].is_ascii_alphabetic() {
        return None;
    }
    const CODES: &[&str] = &[
        "WKL", "KZL", "GBZ", "GAZ", "YYZ", "YBZ", "FBZ", "KL", "LL", "XL", "GL", "KZ", "GZ", "LZ",
        "XZ", "QZ", "AZ", "BZ", "L", "Z",
    ];
    let rest: String = cs[i..].iter().take(3).collect();
    let code = CODES.iter().find(|c| rest.starts_with(**c))?;
    let mut j = i + code.len();
    // 编号数字
    let num_start = j;
    while j < cs.len() && cs[j].is_ascii_digit() {
        j += 1;
    }
    if j == num_start || j - num_start > 3 {
        return None;
    }
    // 可选字母后缀（KL1A）：单字母且其后不是字母
    let mut member: String = cs[i..j].iter().collect();
    if j < cs.len()
        && cs[j].is_ascii_alphabetic()
        && (j + 1 >= cs.len() || !cs[j + 1].is_ascii_alphabetic())
    {
        member.push(cs[j]);
        j += 1;
    } else if j < cs.len() && cs[j].is_ascii_alphabetic() {
        return None; // KL1ABC 之类不是构件编号
    }
    // 跨数 (2) / (2A) / (2跨)
    let mut spans = None;
    let k = skip_spaces(cs, j);
    if k < cs.len() && cs[k] == '(' {
        if let Some((v, e)) = parse_number(cs, k + 1) {
            let mut e2 = e;
            if e2 < cs.len() && (cs[e2] == 'A' || cs[e2] == 'B' || cs[e2] == '跨') {
                e2 += 1;
            }
            if e2 < cs.len() && cs[e2] == ')' && v.fract() == 0.0 && (1.0..=30.0).contains(&v) {
                spans = Some(v as u32);
                j = e2 + 1;
            }
        }
    }
    // 截面 b×h
    let mut section = None;
    let k = skip_spaces(cs, j);
    if let Some((b, e1)) = parse_number(cs, k) {
        let k2 = skip_spaces(cs, e1);
        if k2 < cs.len() && cs[k2] == '×' {
            let k3 = skip_spaces(cs, k2 + 1);
            if let Some((h, e2)) = parse_number(cs, k3) {
                if (50.0..=3000.0).contains(&b) && (50.0..=3000.0).contains(&h) {
                    section = Some((b, h));
                    j = e2;
                }
            }
        }
    }
    if section.is_none() && spans.is_none() && code.len() < 2 {
        return None;
    }
    let mut hit = Hit::blank(RebarKind::MemberSection, j);
    hit.member = Some(member);
    hit.section_mm = section;
    hit.spans = spans;
    hit.confidence = match (section.is_some(), spans.is_some()) {
        (true, true) => 0.95,
        (true, false) => 0.9,
        (false, true) => 0.75,
        (false, false) => 0.6,
    };
    hit.note = if section.is_some() {
        "构件截面标注；配筋长度需结合跨度/层高人工确认".into()
    } else {
        "仅构件编号（无截面）；截面与配筋长度需人工确认".into()
    };
    Some(hit)
}

/// 钢筋符号：Φ（归一化后）或等级字母 A/B/C/D/E（HPB300/HRB335/HRB400/HRB500…的
/// 平法字体符号）。等级字母必须有根数在前（单独 C25 多为混凝土等级，不认）。
fn is_grade_letter(c: char) -> bool {
    matches!(c, 'A' | 'B' | 'C' | 'D' | 'E')
}

/// 纵筋/箍筋：[G|N]根数Φ直径[@间距[/间距][(肢数)]]，或仅 Φ直径。
fn try_rebar(cs: &[char], i: usize) -> Option<Hit> {
    if prev_is_alnum(cs, i) {
        return None;
    }
    let mut j = i;
    // 构造筋 G / 抗扭筋 N 前缀（G4Φ12、N2Φ14）
    let mut prefix: Option<char> = None;
    if (cs[j] == 'G' || cs[j] == 'N') && j + 1 < cs.len() && cs[j + 1].is_ascii_digit() {
        prefix = Some(cs[j]);
        j += 1;
    }
    // 根数
    let mut count: Option<u32> = None;
    if j < cs.len() && cs[j].is_ascii_digit() {
        let (v, e) = parse_number(cs, j)?;
        if v.fract() != 0.0 || !(1.0..=200.0).contains(&v) {
            return None;
        }
        count = Some(v as u32);
        j = skip_spaces(cs, e);
    }
    if j >= cs.len() {
        return None;
    }
    // 符号
    let sym = cs[j];
    let grade_letter = if sym == 'Φ' {
        false
    } else if is_grade_letter(sym) && count.is_some() {
        true
    } else {
        return None;
    };
    j = skip_spaces(cs, j + 1);
    // 直径
    let (diam, e) = parse_number(cs, j)?;
    if !diameter_plausible(diam) {
        return None;
    }
    j = e;

    // 箍筋间距 @100/200(2)
    let k = skip_spaces(cs, j);
    if k < cs.len() && cs[k] == '@' {
        let k2 = skip_spaces(cs, k + 1);
        if let Some((s1, e1)) = parse_number(cs, k2) {
            if spacing_plausible(s1) {
                let mut end = e1;
                let mut s2 = None;
                let k3 = skip_spaces(cs, e1);
                if k3 < cs.len() && cs[k3] == '/' {
                    let k4 = skip_spaces(cs, k3 + 1);
                    if let Some((v2, e2)) = parse_number(cs, k4) {
                        if spacing_plausible(v2) {
                            s2 = Some(v2);
                            end = e2;
                        }
                    }
                }
                // 肢数 (2)
                let mut legs = None;
                let k5 = skip_spaces(cs, end);
                if k5 < cs.len() && cs[k5] == '(' {
                    if let Some((v, e3)) = parse_number(cs, k5 + 1) {
                        if e3 < cs.len()
                            && cs[e3] == ')'
                            && v.fract() == 0.0
                            && (1.0..=12.0).contains(&v)
                        {
                            legs = Some(v as u32);
                            end = e3 + 1;
                        }
                    }
                }
                let mut hit = Hit::blank(RebarKind::Stirrup, end);
                hit.count = count;
                hit.diameter_mm = Some(diam);
                hit.spacing_mm = Some((s1, s2));
                hit.confidence = if legs.is_some() { 0.95 } else { 0.9 };
                if grade_letter {
                    hit.confidence -= 0.05;
                }
                hit.note = match legs {
                    Some(n) => {
                        format!("箍筋（{n}肢）；单根长度/根数需结合构件截面与加密区范围人工确认")
                    }
                    None => "箍筋/分布筋；单根长度/根数需结合构件尺寸与加密区范围人工确认".into(),
                };
                return Some(hit);
            }
        }
        // @ 后间距不合理：退回纵筋处理（不消费 @ 部分）
    }

    // 纵筋
    if prefix.is_some() && count.is_none() {
        return None;
    }
    let mut hit = Hit::blank(RebarKind::Longitudinal, j);
    hit.count = count;
    hit.diameter_mm = Some(diam);
    hit.confidence = match (count.is_some(), grade_letter) {
        (true, false) => 0.9,
        (true, true) => 0.85,
        (false, _) => 0.45, // 仅直径：可能是管径等，需人工确认
    };
    hit.note = match prefix {
        Some('G') => "构造钢筋；单根长度/搭接锚固需人工确认".into(),
        Some('N') => "抗扭钢筋；单根长度/搭接锚固需人工确认".into(),
        _ if count.is_some() => "纵筋；单根长度/搭接锚固需人工确认".into(),
        _ => "仅直径（无根数）；根数与长度需人工确认".into(),
    };
    Some(hit)
}

/// 解析全部文字中的平法标注。一条文字可含多条标注（集中标注多行/分号分隔），
/// 逐条产出；无钢筋特征的普通文字不产生标注。
/// 含「钢筋/配筋/箍筋/纵筋」字样但无可解析数值时产出一条 Other（低置信）。
pub fn parse_rebar_annotations(texts: &[CadTextItem]) -> Vec<RebarAnnotation> {
    let mut out: Vec<RebarAnnotation> = Vec::new();
    for item in texts {
        let cs = normalize(&item.text);
        let mut found = 0usize;
        let mut i = 0usize;
        while i < cs.len() {
            let hit = try_member(&cs, i).or_else(|| try_rebar(&cs, i));
            match hit {
                Some(h) if h.end > i => {
                    let raw: String = cs[i..h.end].iter().collect::<String>().trim().to_string();
                    out.push(RebarAnnotation {
                        raw,
                        layer: item.layer.clone(),
                        x: item.x,
                        y: item.y,
                        kind: h.kind,
                        count: h.count,
                        diameter_mm: h.diameter_mm,
                        spacing_mm: h.spacing_mm,
                        member: h.member,
                        section_mm: h.section_mm,
                        spans: h.spans,
                        confidence: h.confidence.clamp(0.0, 1.0),
                        note: h.note,
                    });
                    found += 1;
                    i = h.end;
                }
                _ => i += 1,
            }
        }
        if found == 0
            && ["钢筋", "配筋", "箍筋", "纵筋"]
                .iter()
                .any(|k| item.text.contains(k))
        {
            out.push(RebarAnnotation {
                raw: item.text.trim().to_string(),
                layer: item.layer.clone(),
                x: item.x,
                y: item.y,
                kind: RebarKind::Other,
                count: None,
                diameter_mm: None,
                spacing_mm: None,
                member: None,
                section_mm: None,
                spans: None,
                confidence: 0.3,
                note: "钢筋相关文字但无可解析的根数/直径/间距；需人工确认".into(),
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(v: &[&str]) -> Vec<CadTextItem> {
        v.iter()
            .map(|t| CadTextItem {
                layer: "REBAR".into(),
                text: t.to_string(),
                x: 100.0,
                y: 200.0,
                block_instance: None,
            })
            .collect()
    }
    fn one(t: &str) -> RebarAnnotation {
        let anns = parse_rebar_annotations(&texts(&[t]));
        assert_eq!(anns.len(), 1, "{t} -> {anns:?}");
        anns.into_iter().next().unwrap()
    }

    #[test]
    fn longitudinal_count_diameter_variants() {
        let a = one("2Φ25");
        assert_eq!(a.kind, RebarKind::Longitudinal);
        assert_eq!(a.count, Some(2));
        assert_eq!(a.diameter_mm, Some(25.0));
        assert!(a.confidence >= 0.85, "{}", a.confidence);
        assert!(a.note.contains("人工确认"));
        assert_eq!((a.layer.as_str(), a.x, a.y), ("REBAR", 100.0, 200.0));

        // 等级字母 C=HRB400
        let a = one("4C25");
        assert_eq!((a.count, a.diameter_mm), (Some(4), Some(25.0)));
        assert_eq!(a.kind, RebarKind::Longitudinal);
        // DXF %%C 写法
        let a = one("2%%C25");
        assert_eq!((a.count, a.diameter_mm), (Some(2), Some(25.0)));
        let a = one("2%%c20");
        assert_eq!((a.count, a.diameter_mm), (Some(2), Some(20.0)));
        // 小写 φ / 西里尔 Ф / 全角
        assert_eq!(one("3φ22").diameter_mm, Some(22.0));
        assert_eq!(one("3Ф22").diameter_mm, Some(22.0));
        assert_eq!(one("２Φ２５").count, Some(2));
        // HRB 牌号前缀不干扰
        let a = one("HRB400 2Φ25");
        assert_eq!((a.count, a.diameter_mm), (Some(2), Some(25.0)));
        // 小数直径
        assert_eq!(one("Φ6.5@200").diameter_mm, Some(6.5));
    }

    #[test]
    fn stirrup_spacing_and_legs() {
        let a = one("Φ8@100/200");
        assert_eq!(a.kind, RebarKind::Stirrup);
        assert_eq!(a.diameter_mm, Some(8.0));
        assert_eq!(a.spacing_mm, Some((100.0, Some(200.0))));
        assert_eq!(a.count, None);

        let a = one("Φ8@100/200(2)");
        assert_eq!(a.spacing_mm, Some((100.0, Some(200.0))));
        assert!(a.note.contains("2肢"), "{}", a.note);
        assert!(a.confidence >= 0.9);

        let a = one("Φ10@150");
        assert_eq!(a.spacing_mm, Some((150.0, None)));
        // 全角括号/间距符号
        let a = one("Φ8＠100/200（4）");
        assert_eq!(a.spacing_mm, Some((100.0, Some(200.0))));
        assert!(a.note.contains("4肢"));
    }

    #[test]
    fn member_section_and_spans() {
        let a = one("KL1(2) 300×600");
        assert_eq!(a.kind, RebarKind::MemberSection);
        assert_eq!(a.member.as_deref(), Some("KL1"));
        assert_eq!(a.spans, Some(2));
        assert_eq!(a.section_mm, Some((300.0, 600.0)));
        assert!(a.confidence >= 0.9);

        let a = one("KZ1 600x600");
        assert_eq!(a.member.as_deref(), Some("KZ1"));
        assert_eq!(a.section_mm, Some((600.0, 600.0)));
        assert_eq!(a.spans, None);

        let a = one("L1(3) 250×500");
        assert_eq!(a.member.as_deref(), Some("L1"));
        assert_eq!(a.spans, Some(3));
        assert_eq!(a.section_mm, Some((250.0, 500.0)));

        // 仅构件编号：低置信
        let a = one("KL2");
        assert_eq!(a.member.as_deref(), Some("KL2"));
        assert_eq!(a.section_mm, None);
        assert!(a.confidence < 0.7);
    }

    #[test]
    fn g_n_prefix_bars() {
        let a = one("G4Φ12");
        assert_eq!(a.kind, RebarKind::Longitudinal);
        assert_eq!((a.count, a.diameter_mm), (Some(4), Some(12.0)));
        assert!(a.note.contains("构造"));
        let a = one("N2Φ14");
        assert_eq!((a.count, a.diameter_mm), (Some(2), Some(14.0)));
        assert!(a.note.contains("抗扭"));
    }

    #[test]
    fn diameter_only_low_confidence() {
        let a = one("Φ25");
        assert_eq!(a.kind, RebarKind::Longitudinal);
        assert_eq!(a.count, None);
        assert!(a.confidence < 0.6, "{}", a.confidence);
    }

    #[test]
    fn concentrated_annotation_multiple_hits() {
        // 集中标注：构件+箍筋+上部筋;下部筋 一条文字多条标注
        let anns = parse_rebar_annotations(&texts(&["KL1(2) 300×600\nΦ8@100/200(2)\n2Φ25;4Φ22"]));
        assert_eq!(anns.len(), 4, "{anns:?}");
        assert_eq!(anns[0].kind, RebarKind::MemberSection);
        assert_eq!(anns[1].kind, RebarKind::Stirrup);
        assert_eq!(anns[2].diameter_mm, Some(25.0));
        assert_eq!(anns[3].count, Some(4));
        // 2Φ25+2Φ22 两排
        let anns = parse_rebar_annotations(&texts(&["2Φ25+2Φ22"]));
        assert_eq!(anns.len(), 2);
    }

    #[test]
    fn ordinary_text_no_annotation() {
        for t in [
            "客厅",
            "卧室 3600×4200",
            "C25混凝土",
            "标高 3.600",
            "M1021",
            "Φ100钢管",
            "1:100",
            "第2层平面图",
            "A4图纸",
            "DN100给水管",
            "300×600", // 无构件编号的尺寸不认截面
        ] {
            let anns = parse_rebar_annotations(&texts(&[t]));
            assert!(anns.is_empty(), "{t} -> {anns:?}");
        }
    }

    #[test]
    fn rebar_keyword_other() {
        let a = one("钢筋保护层厚度见说明");
        assert_eq!(a.kind, RebarKind::Other);
        assert!(a.confidence < 0.5);
    }

    #[test]
    fn unit_weight() {
        assert!((rebar_unit_weight_kg_per_m(25.0) - 3.85625).abs() < 1e-9);
        assert!((rebar_unit_weight_kg_per_m(8.0) - 0.39488).abs() < 1e-9);
        assert_eq!(rebar_unit_weight_kg_per_m(0.0), 0.0);
        assert_eq!(rebar_unit_weight_kg_per_m(-8.0), 0.0);
        assert_eq!(rebar_unit_weight_kg_per_m(f64::NAN), 0.0);
    }

    #[test]
    fn demo_texts_parse() {
        let anns = parse_rebar_annotations(&texts(&[
            "KL1(2) 300×600",
            "2Φ25",
            "Φ8@100/200(2)",
            "KZ1 600x600",
            "G4Φ12",
        ]));
        assert_eq!(anns.len(), 5, "{anns:?}");
        assert!(anns.iter().all(|a| (0.0..=1.0).contains(&a.confidence)));
        assert!(anns.iter().all(|a| a.note.contains("人工确认")));
    }
}

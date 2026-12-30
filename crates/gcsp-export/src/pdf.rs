//! PDF 计算书导出（beta.12）：纯 Rust 手写生成，不引入新依赖、不嵌入字体。
//!
//! 中文显示走 PDF 预定义 CJK 字体机制：Type0 复合字体 + CIDFontType0
//! （Adobe-GB1 字符集）+ 预定义 CMap `UniGB-UCS2-H`，字体名
//! `STSong-Light`，由阅读器自带/替代字体渲染（Acrobat 中文字体包、
//! Edge/Chrome/Foxit 等均可）。文本以 UTF-16BE 十六进制字符串写入
//! 内容流，故中文在字节层即为 UCS-2 编码，与 CMap 对应。
//!
//! 内容：标题/项目名/导出日期、工程量清单表（序号/编码/名称/单位/
//! 工程量，复用 [`crate::bill_of_quantities_rows`] 聚合）、计算式明细
//! （名称含部位/公式/结果含不计入总量标记/来源追溯/状态，取数与 xlsx 计算书一致）、工程
//! 参数表。A4 纵向，多页分页、表头重复、页脚页码（第 X 页 / 共 Y 页）。
//! beta.8：范围参数（全部总表 / 当前计算表），标题块明示口径，
//! 清单与明细按范围过滤行。

use crate::{
    bill_of_quantities_rows_scoped, calc_sheets_for_export, export_scope_label, row_in_scope,
    sheet_display_name,
};
use gcsp_core::{ProjectDoc, ReviewStatus, RowKind, evaluate_tree};
use std::path::Path;

/// 导出 PDF 计算书到 `path`（全部工程总表）。空工程也生成带占位行
/// 的完整文档。
pub fn export_to_pdf(doc: &ProjectDoc, path: &Path) -> Result<(), String> {
    export_to_pdf_scoped(doc, path, None)
}

/// 按范围导出 PDF 计算书（beta.8）：`sheet_id = None` 为全部工程
/// 总表（所有计算表），`Some(id)` 为当前计算表（清单/明细只含该
/// 表行，不计入总量行仍排除出清单总量）。标题块明示导出范围口径。
pub fn export_to_pdf_scoped(
    doc: &ProjectDoc,
    path: &Path,
    sheet_id: Option<&str>,
) -> Result<(), String> {
    let bytes = build_pdf_bytes(doc, &now_parts(), sheet_id);
    std::fs::write(path, bytes).map_err(|e| format!("保存 PDF 失败: {e}"))
}

// ---------- 页面与排版常量（A4，单位 pt） ----------
const PAGE_W: f32 = 595.28;
const PAGE_H: f32 = 841.89;
const MARGIN: f32 = 36.0;
const CONTENT_W: f32 = PAGE_W - 2.0 * MARGIN;
const TOP_Y: f32 = PAGE_H - 42.0;
const BOTTOM_Y: f32 = 52.0; // 页脚上方留白
const CELL_PAD_X: f32 = 4.0;
const CELL_PAD_Y: f32 = 3.0;
const TABLE_FONT: f32 = 9.0;

type Color = (f32, f32, f32);
const BLACK: Color = (0.0, 0.0, 0.0);
const GRAY: Color = (0.42, 0.45, 0.50);
const BORDER: Color = (0.62, 0.66, 0.72);
const HEADER_FILL: Color = (0.937, 0.953, 0.973);
const GROUP_FILL: Color = (0.910, 0.933, 0.961);
const RED: Color = (0.73, 0.11, 0.11);
const GREEN: Color = (0.09, 0.50, 0.22);
const ORANGE: Color = (0.71, 0.33, 0.04);

#[derive(Clone, Copy, PartialEq)]
enum Align {
    Left,
    Center,
    Right,
}

struct Col {
    title: &'static str,
    width: f32,
    align: Align,
}

struct Cell {
    text: String,
    color: Option<Color>,
}

fn cell(text: impl Into<String>) -> Cell {
    Cell {
        text: text.into(),
        color: None,
    }
}

fn cell_colored(text: impl Into<String>, color: Color) -> Cell {
    Cell {
        text: text.into(),
        color: Some(color),
    }
}

enum PdfRow {
    Cells(Vec<Cell>),
    /// 跨整行（分组小计 / 空表占位）
    Span {
        text: String,
        shade: bool,
        bold: bool,
    },
}

// ---------- 文本编码与宽度估算 ----------

/// 文本 → UTF-16BE 十六进制（不含尖括号）。UniGB-UCS2-H 只覆盖 BMP，
/// 非 BMP 字符（emoji 等）与控制字符替换为 `?`/空格，避免乱码占位。
fn utf16be_hex(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 4);
    for ch in text.chars() {
        let ch = if ch.is_control() {
            ' '
        } else if (ch as u32) > 0xFFFF {
            '?'
        } else {
            ch
        };
        out.push_str(&format!("{:04X}", ch as u32));
    }
    out
}

/// 单字宽度（em 倍数）估算，与 STSong-Light/宋体替代字体的实际字宽
/// 近似：汉字/全角 1em，ASCII 按 Times 类比例字宽，²³Φ 等符号单列。
fn char_width_em(ch: char) -> f32 {
    match ch {
        ' ' => 0.278,
        '0'..='9' => 0.5,
        '.' | ',' | ':' | ';' | '!' | '|' | '\'' => 0.278,
        '(' | ')' | '[' | ']' | '{' | '}' => 0.333,
        '-' => 0.333,
        '+' | '=' | '<' | '>' | '~' => 0.564,
        '*' => 0.389,
        '/' | '\\' => 0.278,
        '_' => 0.5,
        '%' => 0.889,
        '&' => 0.778,
        'I' => 0.333,
        'M' => 0.889,
        'W' => 0.944,
        'A'..='Z' => 0.667,
        'i' | 'l' | 'j' => 0.278,
        'f' | 't' | 'r' => 0.333,
        'm' => 0.833,
        'w' => 0.722,
        'a'..='z' => 0.5,
        '²' | '³' => 0.35,
        'Φ' | 'φ' | '°' | '×' | '÷' | '±' | '≤' | '≥' | '≈' => 0.564,
        '·' => 0.278,
        '—' | '…' => 1.0,
        c if is_wide(c) => 1.0,
        c if c.is_ascii() => 0.5,
        _ => 0.6,
    }
}

/// 汉字/假名/谚文/全角等宽字符判定（宋体中均为 1em）。
fn is_wide(ch: char) -> bool {
    matches!(ch as u32,
        0x1100..=0x115F | 0x2E80..=0x303E | 0x3040..=0x33FF | 0x3400..=0x4DBF
        | 0x4E00..=0x9FFF | 0xA000..=0xA4CF | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF
        | 0xFE30..=0xFE6F | 0xFF00..=0xFF60 | 0xFFE0..=0xFFE6)
}

fn text_width(text: &str, size: f32) -> f32 {
    text.chars().map(char_width_em).sum::<f32>() * size
}

/// 按可用宽度逐字折行（公式无空格也须能断行），保留显式 `\n`。
/// 行首不落闭合标点：超宽时把闭合标点并入上一行。
fn wrap_text(text: &str, max_width: f32, size: f32) -> Vec<String> {
    let mut lines = Vec::new();
    for para in text.split('\n') {
        if para.is_empty() {
            lines.push(String::new());
            continue;
        }
        let mut line = String::new();
        let mut line_w = 0.0f32;
        for ch in para.chars() {
            let w = char_width_em(ch) * size;
            let closing_punct = matches!(
                ch,
                '）' | ')' | ']' | '】' | '，' | ',' | '。' | '；' | ';' | '：' | ':'
            );
            if !line.is_empty() && line_w + w > max_width && !closing_punct {
                lines.push(std::mem::take(&mut line));
                line_w = 0.0;
                if ch == ' ' {
                    continue; // 行首空格丢弃
                }
            }
            line.push(ch);
            line_w += w;
        }
        lines.push(line);
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

fn truncate_to_width(text: &str, max_width: f32, size: f32) -> String {
    if text_width(text, size) <= max_width {
        return text.to_string();
    }
    let mut out = String::new();
    let mut w = 0.0f32;
    for ch in text.chars() {
        let cw = char_width_em(ch) * size;
        if w + cw + char_width_em('…') * size > max_width {
            break;
        }
        out.push(ch);
        w += cw;
    }
    out.push('…');
    out
}

// ---------- 日期（无 chrono 依赖：SystemTime + 民用历算法） ----------

struct NowParts {
    /// 导出日期 `YYYY-MM-DD`
    date: String,
    /// PDF /CreationDate 格式 `D:YYYYMMDDHHmmSS+08'00'`
    pdf_date: String,
}

/// 当前时间（中国标准时间 UTC+8，本应用目标用户时区）。
fn now_parts() -> NowParts {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
        + 8 * 3600;
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    let (hh, mm, ss) = (tod / 3600, (tod % 3600) / 60, tod % 60);
    NowParts {
        date: format!("{y:04}-{m:02}-{d:02}"),
        pdf_date: format!("D:{y:04}{m:02}{d:02}{hh:02}{mm:02}{ss:02}+08'00'"),
    }
}

/// Unix 纪元天数 → (年, 月, 日)，Howard Hinnant 的 civil_from_days 算法。
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

// ---------- 页面排版器 ----------

struct Layout {
    pages: Vec<String>,
    cur: String,
    /// 当前可用区域顶边 y（向下排版）
    y: f32,
}

impl Layout {
    fn new() -> Self {
        Self {
            pages: Vec::new(),
            cur: String::new(),
            y: TOP_Y,
        }
    }

    fn new_page(&mut self) {
        self.pages.push(std::mem::take(&mut self.cur));
        self.y = TOP_Y;
    }

    fn finish(mut self) -> Vec<String> {
        self.pages.push(self.cur);
        self.pages
    }

    /// 在 (x, baseline) 画一行文本；align 决定 x 的含义（左/中/右）。
    /// bold 用描边渲染模式（Tr 2）模拟加粗（预定义字体无粗体变体）。
    fn text(
        &mut self,
        x: f32,
        baseline: f32,
        size: f32,
        s: &str,
        align: Align,
        bold: bool,
        color: Color,
    ) {
        if s.is_empty() {
            return;
        }
        let w = text_width(s, size);
        let x = match align {
            Align::Left => x,
            Align::Center => x - w / 2.0,
            Align::Right => x - w,
        };
        let (r, g, b) = color;
        if bold {
            self.cur.push_str(&format!(
                "{r:.3} {g:.3} {b:.3} rg {r:.3} {g:.3} {b:.3} RG 2 Tr 0.35 w\n"
            ));
        } else {
            self.cur
                .push_str(&format!("{r:.3} {g:.3} {b:.3} rg 0 Tr\n"));
        }
        self.cur.push_str(&format!(
            "BT /F1 {size:.2} Tf 1 0 0 1 {x:.2} {baseline:.2} Tm <{}> Tj ET\n",
            utf16be_hex(s)
        ));
        if bold {
            self.cur.push_str("0 Tr\n");
        }
    }

    fn fill_rect(&mut self, x: f32, y_top: f32, w: f32, h: f32, color: Color) {
        let (r, g, b) = color;
        self.cur.push_str(&format!(
            "{r:.3} {g:.3} {b:.3} rg {x:.2} {:.2} {w:.2} {h:.2} re f\n",
            y_top - h
        ));
    }

    fn stroke_rect(&mut self, x: f32, y_top: f32, w: f32, h: f32) {
        let (r, g, b) = BORDER;
        self.cur.push_str(&format!(
            "{r:.3} {g:.3} {b:.3} RG 0.5 w {x:.2} {:.2} {w:.2} {h:.2} re S\n",
            y_top - h
        ));
    }

    fn vline(&mut self, x: f32, y_top: f32, h: f32) {
        let (r, g, b) = BORDER;
        self.cur.push_str(&format!(
            "{r:.3} {g:.3} {b:.3} RG 0.5 w {x:.2} {y_top:.2} m {x:.2} {:.2} l S\n",
            y_top - h
        ));
    }

    fn hline(&mut self, x: f32, y: f32, w: f32, color: Color, width: f32) {
        let (r, g, b) = color;
        self.cur.push_str(&format!(
            "{r:.3} {g:.3} {b:.3} RG {width:.2} w {x:.2} {y:.2} m {:.2} {y:.2} l S\n",
            x + w
        ));
    }

    /// 章节标题；保证标题后至少能放下表头 + 一行，否则先分页。
    fn section_title(&mut self, title: &str) {
        if self.y - 64.0 < BOTTOM_Y {
            self.new_page();
        }
        self.text(MARGIN, self.y - 12.5, 12.5, title, Align::Left, true, BLACK);
        self.y -= 20.0;
        self.hline(MARGIN, self.y, CONTENT_W, BORDER, 0.8);
        self.y -= 6.0;
    }

    /// 画一张表：表头在每页重复；行放不下时整行移至下一页，
    /// 单行高过整页时按行拆分跨页（续页仍重复表头）。
    fn table(&mut self, cols: &[Col], rows: &[PdfRow]) {
        debug_assert!((cols.iter().map(|c| c.width).sum::<f32>() - CONTENT_W).abs() < 1.0);
        let line_h = TABLE_FONT * 1.35;
        let header_lines: Vec<Vec<String>> = cols
            .iter()
            .map(|c| wrap_text(c.title, c.width - 2.0 * CELL_PAD_X, TABLE_FONT))
            .collect();
        let header_h = header_lines.iter().map(|l| l.len()).max().unwrap_or(1) as f32 * line_h
            + 2.0 * CELL_PAD_Y;

        // 闭包借用冲突，表头绘制写成内联代码块宏式重复
        macro_rules! draw_header {
            () => {{
                if self.y - header_h < BOTTOM_Y {
                    self.new_page();
                }
                let y_top = self.y;
                self.fill_rect(MARGIN, y_top, CONTENT_W, header_h, HEADER_FILL);
                self.stroke_rect(MARGIN, y_top, CONTENT_W, header_h);
                let mut x = MARGIN;
                for (col, lines) in cols.iter().zip(header_lines.iter()) {
                    if x > MARGIN {
                        self.vline(x, y_top, header_h);
                    }
                    for (i, line) in lines.iter().enumerate() {
                        let baseline = y_top - CELL_PAD_Y - TABLE_FONT - i as f32 * line_h;
                        self.text(
                            x + col.width / 2.0,
                            baseline,
                            TABLE_FONT,
                            line,
                            Align::Center,
                            true,
                            BLACK,
                        );
                    }
                    x += col.width;
                }
                self.y -= header_h;
            }};
        }

        draw_header!();
        for row in rows {
            // 预折行：每列（或跨行文本）一组行
            let (wrapped, shade, bold): (Vec<Vec<String>>, bool, bool) = match row {
                PdfRow::Cells(cells) => (
                    cols.iter()
                        .zip(cells.iter())
                        .map(|(col, c)| {
                            wrap_text(&c.text, col.width - 2.0 * CELL_PAD_X, TABLE_FONT)
                        })
                        .collect(),
                    false,
                    false,
                ),
                PdfRow::Span { text, shade, bold } => (
                    vec![wrap_text(text, CONTENT_W - 2.0 * CELL_PAD_X, TABLE_FONT)],
                    *shade,
                    *bold,
                ),
            };
            let total_lines = wrapped.iter().map(|l| l.len()).max().unwrap_or(1);
            let total_h = total_lines as f32 * line_h + 2.0 * CELL_PAD_Y;
            // 整行能放进一整页、但当前页放不下 → 整行移下一页
            if total_h <= TOP_Y - BOTTOM_Y - header_h && self.y - total_h < BOTTOM_Y {
                self.new_page();
                draw_header!();
            }
            let mut offset = 0usize;
            while offset < total_lines {
                let avail = self.y - BOTTOM_Y;
                let max_lines = ((avail - 2.0 * CELL_PAD_Y) / line_h).floor() as i32;
                if max_lines < 1 {
                    self.new_page();
                    draw_header!();
                    continue;
                }
                let take = (total_lines - offset).min(max_lines as usize);
                let chunk_h = take as f32 * line_h + 2.0 * CELL_PAD_Y;
                let y_top = self.y;
                if shade {
                    self.fill_rect(MARGIN, y_top, CONTENT_W, chunk_h, GROUP_FILL);
                }
                self.stroke_rect(MARGIN, y_top, CONTENT_W, chunk_h);
                match row {
                    PdfRow::Cells(cells) => {
                        let mut x = MARGIN;
                        for (ci, col) in cols.iter().enumerate() {
                            if ci > 0 {
                                self.vline(x, y_top, chunk_h);
                            }
                            let color = cells[ci].color.unwrap_or(BLACK);
                            for i in 0..take {
                                let Some(line) = wrapped[ci].get(offset + i) else {
                                    break;
                                };
                                let baseline = y_top - CELL_PAD_Y - TABLE_FONT - i as f32 * line_h;
                                let (tx, align) = match col.align {
                                    Align::Left => (x + CELL_PAD_X, Align::Left),
                                    Align::Center => (x + col.width / 2.0, Align::Center),
                                    Align::Right => (x + col.width - CELL_PAD_X, Align::Right),
                                };
                                self.text(tx, baseline, TABLE_FONT, line, align, false, color);
                            }
                            x += col.width;
                        }
                    }
                    PdfRow::Span { .. } => {
                        for i in 0..take {
                            let Some(line) = wrapped[0].get(offset + i) else {
                                break;
                            };
                            let baseline = y_top - CELL_PAD_Y - TABLE_FONT - i as f32 * line_h;
                            self.text(
                                MARGIN + CELL_PAD_X,
                                baseline,
                                TABLE_FONT,
                                line,
                                Align::Left,
                                bold,
                                BLACK,
                            );
                        }
                    }
                }
                self.y -= chunk_h;
                offset += take;
                if offset < total_lines {
                    self.new_page();
                    draw_header!();
                }
            }
        }
        self.y -= 14.0; // 表后间距
    }
}

// ---------- 内容组装（取数与 xlsx 一致） ----------

fn fmt_qty(v: f64, decimals: u8) -> String {
    format!("{:.*}", decimals.min(6) as usize, v)
}

/// 参数值：去掉无意义尾零（3.0 → "3"，0.24 → "0.24"）。
fn fmt_num(v: f64) -> String {
    if !v.is_finite() {
        return format!("{v}");
    }
    let s = format!("{v:.6}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" || s.is_empty() {
        "0".into()
    } else {
        s.into()
    }
}

fn build_pages(doc: &ProjectDoc, now: &NowParts, sheet_id: Option<&str>) -> Vec<String> {
    // 同 xlsx：规范化多表结构后取数，不改调用方 doc
    let mut owned = doc.clone();
    owned.ensure_sheets();
    let doc = &owned;
    let mut layout = Layout::new();
    let project = if doc.project_name.trim().is_empty() {
        "（未命名工程）".to_string()
    } else {
        doc.project_name.trim().to_string()
    };

    // ---- 标题块：标题 / 项目名 / 日期 ----
    layout.text(
        PAGE_W / 2.0,
        layout.y - 19.0,
        19.0,
        "工程量计算书",
        Align::Center,
        true,
        BLACK,
    );
    layout.y -= 36.0;
    for line in wrap_text(&project, CONTENT_W, 13.0) {
        layout.text(
            PAGE_W / 2.0,
            layout.y - 13.0,
            13.0,
            &line,
            Align::Center,
            false,
            BLACK,
        );
        layout.y -= 19.0;
    }
    // 导出范围口径（beta.8）：标题块明示全部总表 / 当前计算表
    let scope_label = export_scope_label(doc, sheet_id);
    layout.text(
        PAGE_W / 2.0,
        layout.y - 11.0,
        11.0,
        &format!("导出范围：{scope_label}"),
        Align::Center,
        true,
        BLACK,
    );
    layout.y -= 20.0;
    let item_count = doc
        .rows
        .iter()
        .filter(|r| r.kind == RowKind::Item && row_in_scope(doc, r, sheet_id))
        .count();
    let bill = bill_of_quantities_rows_scoped(doc, sheet_id);
    let meta = format!(
        "导出日期：{}　计算行 {} 行　清单 {} 项",
        now.date,
        item_count,
        bill.len()
    );
    layout.text(
        PAGE_W / 2.0,
        layout.y - 9.5,
        9.5,
        &meta,
        Align::Center,
        false,
        GRAY,
    );
    layout.y -= 18.0;
    layout.hline(MARGIN, layout.y, CONTENT_W, BLACK, 1.0);
    layout.y -= 18.0;

    // ---- 一、工程量清单（序号/编码/名称/单位/工程量） ----
    layout.section_title("一、工程量清单");
    let bill_cols = [
        Col {
            title: "序号",
            width: 36.0,
            align: Align::Center,
        },
        Col {
            title: "项目编码",
            width: 92.0,
            align: Align::Center,
        },
        Col {
            title: "项目名称",
            width: 235.28,
            align: Align::Left,
        },
        Col {
            title: "单位",
            width: 48.0,
            align: Align::Center,
        },
        Col {
            title: "工程量",
            width: 112.0,
            align: Align::Right,
        },
    ];
    let bill_rows: Vec<PdfRow> = if bill.is_empty() {
        vec![PdfRow::Span {
            text: "（暂无工程量清单项）".into(),
            shade: false,
            bold: false,
        }]
    } else {
        bill.iter()
            .map(|b| {
                let mut name = b.item_name.clone();
                if !b.item_feature.trim().is_empty() {
                    name.push('\n');
                    name.push_str(b.item_feature.trim());
                }
                let mut qty = fmt_qty(b.quantity, doc.total_decimals);
                if b.error_row_count > 0 {
                    qty.push_str(&format!("\n（{} 行求值错误未计入）", b.error_row_count));
                }
                PdfRow::Cells(vec![
                    cell(b.seq.to_string()),
                    cell(if b.item_code.trim().is_empty() {
                        "—".into()
                    } else {
                        b.item_code.clone()
                    }),
                    cell(name),
                    cell(b.unit.clone()),
                    cell_colored(qty, if b.error_row_count > 0 { RED } else { BLACK }),
                ])
            })
            .collect()
    };
    layout.table(&bill_cols, &bill_rows);

    // ---- 二、计算式明细（名称/部位/公式/结果/来源/状态，
    // beta.9 部位独立列在名称后，与计算书/Excel 列序一致） ----
    layout.section_title("二、计算式明细");
    let detail_cols = [
        Col {
            title: "项目名称",
            width: 92.0,
            align: Align::Left,
        },
        Col {
            title: "部位",
            width: 64.0,
            align: Align::Left,
        },
        Col {
            title: "计算公式",
            width: 140.28,
            align: Align::Left,
        },
        Col {
            title: "结果",
            width: 72.0,
            align: Align::Right,
        },
        Col {
            title: "来源追溯",
            width: 87.0,
            align: Align::Left,
        },
        Col {
            title: "核对状态",
            width: 68.0,
            align: Align::Center,
        },
    ];
    let evals = evaluate_tree(doc);
    let scoped_rows: Vec<(&gcsp_core::CalcRow, &gcsp_core::EvalRowOutput)> = doc
        .rows
        .iter()
        .zip(evals.iter())
        .filter(|(row, _)| row_in_scope(doc, row, sheet_id))
        .collect();
    // 全部总表且多张计算表时，明细名称格标注所属计算表防混读
    let show_sheet_line = sheet_id.is_none() && calc_sheets_for_export(doc, None).len() > 1;
    let detail_rows: Vec<PdfRow> = if scoped_rows.is_empty() {
        vec![PdfRow::Span {
            text: "（暂无计算行）".into(),
            shade: false,
            bold: false,
        }]
    } else {
        scoped_rows
            .iter()
            .map(|(row, ev)| {
                let indent = "  ".repeat(row.level as usize);
                if row.kind == RowKind::Group {
                    let subtotal = if let Some((v, u)) = &ev.single_unit_sum {
                        format!("　小计 {} {}", fmt_qty(*v, doc.total_decimals), u)
                    } else if !ev.group_totals.is_empty() {
                        let parts: Vec<String> = ev
                            .group_totals
                            .iter()
                            .map(|(u, v)| format!("{} {}", fmt_qty(*v, doc.total_decimals), u))
                            .collect();
                        format!("　小计 {}", parts.join(" | "))
                    } else {
                        String::new()
                    };
                    return PdfRow::Span {
                        text: format!("{indent}{}{subtotal}", row.name),
                        shade: true,
                        bold: true,
                    };
                }
                let mut name = format!("{indent}{}", row.name);
                if show_sheet_line {
                    name.push_str(&format!(
                        "\n计算表：{}",
                        sheet_display_name(doc, &doc.effective_sheet_id(row))
                    ));
                }
                if !row.note.trim().is_empty() {
                    name.push_str(&format!("\n备注：{}", row.note.trim()));
                }
                let mut formula = row.formula.clone();
                let count = row.count_expr.trim();
                if !count.is_empty() && count != "1" {
                    formula.push_str(&format!("\n× ({count})"));
                }
                let (result, result_color) = match &ev.subtotal {
                    Ok(v) => {
                        // 不计入总量行（beta.7）：行量照常列示并明示
                        // 未进清单/小计合计，灰字区分计入行
                        let mut text =
                            format!("{} {}", fmt_qty(*v, doc.total_decimals), row.unit.trim())
                                .trim()
                                .to_string();
                        if row.exclude_from_total {
                            text.push_str("\n（不计入总量）");
                        }
                        (text, if row.exclude_from_total { GRAY } else { BLACK })
                    }
                    Err(e) => (format!("错误：{e}"), RED),
                };
                // 来源追溯：与 xlsx 计算书一致（标签优先，量测 ID 兜底）
                let source = row
                    .source_label
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| {
                        row.source_measurement_id.as_ref().and_then(|mid| {
                            doc.measurements
                                .iter()
                                .find(|m| &m.id == mid)
                                .map(|m| format!("{} ({mid})", m.label))
                        })
                    })
                    .or_else(|| row.source_measurement_id.clone())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| "—".into());
                let status = row.effective_review_status(ev.subtotal.is_err());
                let status_text = if row.locked {
                    format!("{}（锁定）", status.label())
                } else {
                    status.label().to_string()
                };
                let status_color = match status {
                    ReviewStatus::Verified => GREEN,
                    ReviewStatus::ManualOverride => ORANGE,
                    ReviewStatus::Error => RED,
                    _ => BLACK,
                };
                PdfRow::Cells(vec![
                    cell(name),
                    cell(row.location.trim().to_string()),
                    cell(formula),
                    cell_colored(result, result_color),
                    cell(source),
                    cell_colored(status_text, status_color),
                ])
            })
            .collect()
    };
    layout.table(&detail_cols, &detail_rows);

    // ---- 三、工程参数表 ----
    layout.section_title("三、工程参数表");
    let param_cols = [
        Col {
            title: "参数名（公式变量）",
            width: 120.0,
            align: Align::Left,
        },
        Col {
            title: "值",
            width: 76.0,
            align: Align::Right,
        },
        Col {
            title: "单位",
            width: 52.0,
            align: Align::Center,
        },
        Col {
            title: "分组",
            width: 72.0,
            align: Align::Center,
        },
        Col {
            title: "说明",
            width: 203.28,
            align: Align::Left,
        },
    ];
    let param_rows: Vec<PdfRow> = if doc.parameters.is_empty() {
        vec![PdfRow::Span {
            text: "（未设置工程参数，公式中的层高/墙厚等需在参数表维护）".into(),
            shade: false,
            bold: false,
        }]
    } else {
        doc.parameters
            .iter()
            .map(|p| {
                PdfRow::Cells(vec![
                    cell(p.name.clone()),
                    cell(fmt_num(p.value)),
                    cell(p.unit.clone()),
                    cell(p.group.clone()),
                    cell(p.note.clone()),
                ])
            })
            .collect()
    };
    layout.table(&param_cols, &param_rows);

    // ---- 页脚：项目名（左）/ 第 X 页 共 Y 页（中）/ 日期（右） ----
    let mut pages = layout.finish();
    let total = pages.len();
    for (i, page) in pages.iter_mut().enumerate() {
        let mut footer = Layout {
            pages: Vec::new(),
            cur: String::new(),
            y: TOP_Y,
        };
        footer.hline(MARGIN, 40.0, CONTENT_W, BORDER, 0.5);
        let left = truncate_to_width(&project, 190.0, 8.5);
        footer.text(MARGIN, 28.0, 8.5, &left, Align::Left, false, GRAY);
        footer.text(
            PAGE_W / 2.0,
            28.0,
            8.5,
            &format!("第 {} 页 / 共 {} 页", i + 1, total),
            Align::Center,
            false,
            GRAY,
        );
        footer.text(
            PAGE_W - MARGIN,
            28.0,
            8.5,
            &now.date,
            Align::Right,
            false,
            GRAY,
        );
        page.push_str(&footer.cur);
    }
    pages
}

// ---------- PDF 文件组装（对象 / xref / trailer） ----------

fn build_pdf_bytes(doc: &ProjectDoc, now: &NowParts, sheet_id: Option<&str>) -> Vec<u8> {
    let pages = build_pages(doc, now, sheet_id);
    let page_count = pages.len();

    // 对象编号：1 Catalog / 2 Pages / 3 Type0 字体 / 4 CIDFont /
    // 5 FontDescriptor / 6 Info / 7.. 每页 Page+Contents 成对
    let first_page_obj = 7usize;
    let kids: Vec<String> = (0..page_count)
        .map(|i| format!("{} 0 R", first_page_obj + i * 2))
        .collect();
    let project = if doc.project_name.trim().is_empty() {
        "工程量计算书".to_string()
    } else {
        format!("{} - 工程量计算书", doc.project_name.trim())
    };

    let mut objects: Vec<String> = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        format!(
            "<< /Type /Pages /Kids [{}] /Count {} >>",
            kids.join(" "),
            page_count
        ),
        // Type0 复合字体：预定义 CMap UniGB-UCS2-H（UCS-2 → Adobe-GB1 CID）
        "<< /Type /Font /Subtype /Type0 /BaseFont /STSong-Light \
         /Encoding /UniGB-UCS2-H /DescendantFonts [4 0 R] >>"
            .into(),
        "<< /Type /Font /Subtype /CIDFontType0 /BaseFont /STSong-Light \
         /CIDSystemInfo << /Registry (Adobe) /Ordering (GB1) /Supplement 2 >> \
         /FontDescriptor 5 0 R /DW 1000 >>"
            .into(),
        "<< /Type /FontDescriptor /FontName /STSong-Light /Flags 6 \
         /FontBBox [0 -200 1000 900] /Ascent 880 /Descent -120 \
         /CapHeight 700 /StemV 80 /ItalicAngle 0 >>"
            .into(),
        format!(
            // PDF 文本字符串用 UTF-16BE 时须带 FEFF 字节序标记
            "<< /Title <FEFF{}> /Author <FEFF{}> /Producer (songshu-qto gcsp-export) \
             /CreationDate ({}) /ModDate ({}) >>",
            utf16be_hex(&project),
            utf16be_hex("松鼠算量"),
            now.pdf_date,
            now.pdf_date
        ),
    ];
    for (i, content) in pages.iter().enumerate() {
        let content_obj = first_page_obj + i * 2 + 1;
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {PAGE_W:.2} {PAGE_H:.2}] \
             /Resources << /Font << /F1 3 0 R >> >> /Contents {content_obj} 0 R >>"
        ));
        objects.push(format!(
            "<< /Length {} >>\nstream\n{}endstream",
            content.len(),
            content
        ));
    }

    let mut out: Vec<u8> = Vec::new();
    out.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");
    let mut offsets = Vec::with_capacity(objects.len());
    for (i, obj) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{}\nendobj\n", i + 1, obj).as_bytes());
    }
    let xref_pos = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for off in &offsets {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R /Info 6 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use gcsp_core::{CalcRow, MeasureKind, MeasurementRecord, Specialty};

    fn sample_doc() -> ProjectDoc {
        let meas = MeasurementRecord {
            id: "D01_M001".into(),
            drawing_id: "D01".into(),
            layer: "ROOM".into(),
            kind: MeasureKind::Area,
            raw_value: 22.68,
            unit: "m²".into(),
            label: "D01 / ROOM / 闭合#1 / 面积".into(),
        };
        let mut wall = CalcRow::item(
            1,
            Specialty::Civil,
            "",
            "砌体墙",
            "42*层高*墙厚",
            "1",
            "m³",
            "",
        );
        wall.item_code = "010401001001".into();
        wall.item_feature = "240厚页岩砖".into();
        let ground = CalcRow::item_from_measurement(
            1,
            Specialty::Decoration,
            "房间地面",
            "D01_M001[面积]",
            "m²",
            "",
            &meas,
        );
        ProjectDoc {
            project_name: "测试工程".into(),
            rows: vec![CalcRow::group(0, Specialty::Civil, "土建"), wall, ground],
            measurements: vec![meas],
            parameters: gcsp_core::default_parameters(),
            ..Default::default()
        }
    }

    fn fixed_now() -> NowParts {
        NowParts {
            date: "2026-12-25".into(),
            pdf_date: "D:20261225220000+08'00'".into(),
        }
    }

    fn count_pages(bytes: &[u8]) -> usize {
        // "/Type /Page " 带尾空格，区别于 "/Type /Pages"
        String::from_utf8_lossy(bytes)
            .matches("/Type /Page ")
            .count()
    }

    #[test]
    fn pdf_header_cmap_font_and_chinese_hex() {
        let bytes = build_pdf_bytes(&sample_doc(), &fixed_now(), None);
        assert!(bytes.starts_with(b"%PDF"), "须以 %PDF 开头");
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("/UniGB-UCS2-H"), "须含预定义 CMap");
        assert!(text.contains("/Subtype /Type0"), "须为 Type0 复合字体");
        assert!(
            text.contains("/Subtype /CIDFontType0"),
            "须含 CIDFont 后代字体"
        );
        assert!(
            text.contains("/BaseFont /STSong-Light"),
            "字体名 STSong-Light"
        );
        assert!(text.contains("/Ordering (GB1)"), "Adobe-GB1 字符集");
        assert!(count_pages(&bytes) >= 1, "页数 >= 1");
        assert!(text.contains("/Count 1") || count_pages(&bytes) > 1);
        // 中文以 UTF-16BE hex 出现：工=U+5DE5 程=U+7A0B 量=U+91CF
        assert!(text.contains("5DE57A0B91CF"), "「工程量」UTF-16BE hex");
        assert!(text.contains(&utf16be_hex("工程量计算书")), "标题 hex");
        assert!(text.contains(&utf16be_hex("测试工程")), "项目名 hex");
        assert!(text.contains(&utf16be_hex("砌体墙")), "清单名称 hex");
        assert!(text.contains(&utf16be_hex("来源追溯")), "明细表头 hex");
        assert!(text.contains(&utf16be_hex("工程参数表")), "参数表标题 hex");
        assert!(text.contains(&utf16be_hex("第 1 页 / 共 1 页")), "页码 hex");
        // 日期与数值（ASCII 也走 UTF-16BE）
        assert!(text.contains(&utf16be_hex("导出日期：2026-12-25")));
        assert!(text.contains(&utf16be_hex("010401001001")), "清单编码");
        // xref/trailer 完整
        assert!(text.contains("startxref") && text.trim_end().ends_with("%%EOF"));
    }

    #[test]
    fn export_to_pdf_writes_file_and_empty_doc_ok() {
        let path = std::env::temp_dir().join("gcsp_export_test.pdf");
        export_to_pdf(&sample_doc(), &path).expect("export pdf");
        let bytes = std::fs::read(&path).expect("pdf exists");
        assert!(bytes.starts_with(b"%PDF"));
        assert!(bytes.len() > 1000);

        // 空项目：无行、无参数、无项目名也不崩，仍有占位表与页码
        let empty = ProjectDoc {
            project_name: String::new(),
            rows: Vec::new(),
            parameters: Vec::new(),
            ..Default::default()
        };
        let bytes = build_pdf_bytes(&empty, &fixed_now(), None);
        assert!(bytes.starts_with(b"%PDF"));
        assert!(count_pages(&bytes) >= 1);
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains(&utf16be_hex("（暂无工程量清单项）")));
        assert!(text.contains(&utf16be_hex("（暂无计算行）")));
        assert!(text.contains(&utf16be_hex("（未设置工程参数")));
        let path2 = std::env::temp_dir().join("gcsp_export_empty_test.pdf");
        export_to_pdf(&empty, &path2).expect("export empty pdf");

        // 路径不可写时报错而非 panic
        let bad = std::env::temp_dir().join("gcsp_no_such_dir_xyz/out.pdf");
        assert!(
            export_to_pdf(&empty, &bad)
                .unwrap_err()
                .contains("保存 PDF 失败")
        );
    }

    #[test]
    fn pdf_paginates_with_repeated_header_and_page_numbers() {
        // 120 个不同清单项：清单表与明细表都必然跨页
        let rows: Vec<CalcRow> = (1..=120)
            .map(|i| {
                CalcRow::item(
                    1,
                    Specialty::Civil,
                    "",
                    format!("构件{i:03}混凝土"),
                    "2.4*2.4*0.3[下阶]+1.5*2.1[扣洞口面积修正项]",
                    "1",
                    "m³",
                    "",
                )
            })
            .collect();
        let doc = ProjectDoc {
            rows,
            ..sample_doc()
        };
        let bytes = build_pdf_bytes(&doc, &fixed_now(), None);
        let pages = count_pages(&bytes);
        assert!(pages >= 3, "120 行应多页，实际 {pages} 页");
        let text = String::from_utf8_lossy(&bytes);
        assert!(
            text.contains(&format!("/Count {pages}")),
            "Pages /Count 与实际页数一致"
        );
        // 表头重复：清单表头「序号」在多页出现
        let header_hex = utf16be_hex("序号");
        assert!(
            text.matches(&header_hex).count() >= 2,
            "清单表头应在续页重复"
        );
        // 每页页脚页码
        for i in 1..=pages {
            assert!(
                text.contains(&utf16be_hex(&format!("第 {i} 页 / 共 {pages} 页"))),
                "缺第 {i} 页页码"
            );
        }
    }

    #[test]
    fn utf16be_hex_and_date_conversion() {
        assert_eq!(utf16be_hex("工程"), "5DE57A0B");
        assert_eq!(utf16be_hex("A1"), "00410031");
        assert_eq!(utf16be_hex(""), "");
        // 非 BMP（emoji）替换为 ?，控制字符替换为空格
        assert_eq!(utf16be_hex("🔒"), "003F");
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(20_000), (2024, 10, 4));
        // 折行：长公式按宽度断行且不丢字
        let lines = wrap_text("42*层高*墙厚+10*层高*墙厚", 60.0, 9.0);
        assert!(lines.len() > 1);
        assert_eq!(lines.concat(), "42*层高*墙厚+10*层高*墙厚");
    }
}

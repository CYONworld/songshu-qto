use gcsp_core::formula::{parse_formula, to_excel_formula};
use gcsp_core::{evaluate_tree, ProjectDoc, RowKind};
use rust_xlsxwriter::*;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

pub fn export_to_xlsx(doc: &ProjectDoc, path: &Path) -> Result<(), String> {
    let evals = evaluate_tree(doc);
    let mut workbook = Workbook::new();

    let title_fmt = Format::new().set_bold().set_font_size(14).set_align(FormatAlign::Center);
    let header_fmt = Format::new()
        .set_bold().set_background_color(Color::RGB(0x1F4E78)).set_font_color(Color::White)
        .set_border(FormatBorder::Thin).set_align(FormatAlign::Center).set_align(FormatAlign::VerticalCenter);
    let grp0_fmt = Format::new().set_bold().set_background_color(Color::RGB(0xD9E5F5)).set_border(FormatBorder::Thin);
    let grp1_fmt = Format::new().set_bold().set_background_color(Color::RGB(0xEBF2FA)).set_border(FormatBorder::Thin);
    let grp2_fmt = Format::new().set_bold().set_background_color(Color::RGB(0xF5F8FC)).set_border(FormatBorder::Thin);
    let text_fmt = Format::new().set_border(FormatBorder::Thin);
    let center_fmt = Format::new().set_border(FormatBorder::Thin).set_align(FormatAlign::Center);
    let num_fmt = Format::new().set_border(FormatBorder::Thin).set_num_format("0.000");
    let subtotal_fmt = Format::new()
        .set_bold().set_border(FormatBorder::Thin).set_background_color(Color::RGB(0xF8FAFC)).set_num_format("0.000");

    let mut ws_summary = Worksheet::new();
    ws_summary.set_name("工程量分类汇总表").map_err(|e| e.to_string())?;

    let mut ws_detail = Worksheet::new();
    ws_detail.set_name("树状工程量计算书").map_err(|e| e.to_string())?;

    ws_detail
        .merge_range(0, 0, 0, 9, &format!("{} - 工程量计算书（树状全景表）", doc.project_name), &title_fmt)
        .map_err(|e| e.to_string())?;
    ws_detail.set_row_height(0, 28).map_err(|e| e.to_string())?;

    let headers = [
        "层级/行号", "专业", "变量名", "分部分项 / 构件名称", "计算式（含注释）",
        "算式结果(公式)", "数量/系数", "工程量小计(公式)", "单位", "分部小计 / 备注",
    ];
    let widths = [11.0, 10.0, 10.0, 30.0, 42.0, 16.0, 12.0, 18.0, 8.0, 28.0];
    for (col, (h, w)) in headers.iter().zip(widths.iter()).enumerate() {
        ws_detail.set_column_width(col as u16, *w).map_err(|e| e.to_string())?;
        ws_detail.write_with_format(1, col as u16, *h, &header_fmt).map_err(|e| e.to_string())?;
    }
    ws_detail.set_row_height(1, 24).map_err(|e| e.to_string())?;
    ws_detail.set_freeze_panes(2, 0).map_err(|e| e.to_string())?;

    let mut var_cell_map: HashMap<String, String> = HashMap::new();
    let mut excel_row: u32 = 2;
    let mut summary_items: BTreeMap<(String, String, String), f64> = BTreeMap::new();

    for (row, ev) in doc.rows.iter().zip(evals.iter()) {
        let indent = "  ".repeat(row.level as usize);
        if row.kind == RowKind::Group {
            let gfmt = match row.level {
                0 => &grp0_fmt,
                1 => &grp1_fmt,
                _ => &grp2_fmt,
            };
            let grp_sum_text = if ev.group_totals.is_empty() {
                String::new()
            } else {
                ev.group_totals
                    .iter()
                    .map(|(u, v)| format!("{u}: {v:.3}"))
                    .collect::<Vec<_>>()
                    .join(" | ")
            };
            ws_detail.write_with_format(excel_row, 0, ev.tree_code.as_str(), gfmt).map_err(|e| e.to_string())?;
            ws_detail.write_with_format(excel_row, 1, row.specialty.label(), gfmt).map_err(|e| e.to_string())?;
            ws_detail.write_with_format(excel_row, 2, "", gfmt).map_err(|e| e.to_string())?;
            ws_detail.write_with_format(excel_row, 3, &format!("{indent}{}", row.name), gfmt).map_err(|e| e.to_string())?;
            for c in 4..9 {
                ws_detail.write_with_format(excel_row, c, "", gfmt).map_err(|e| e.to_string())?;
            }
            ws_detail.write_with_format(excel_row, 9, &grp_sum_text, gfmt).map_err(|e| e.to_string())?;
            ws_detail.set_row_height(excel_row, 22).map_err(|e| e.to_string())?;
            excel_row += 1;
            continue;
        }

        let r1_idx = excel_row + 1;
        let (f_cell, g_cell, h_cell) = (format!("F{r1_idx}"), format!("G{r1_idx}"), format!("H{r1_idx}"));

        ws_detail.write_with_format(excel_row, 0, ev.seq_label.as_str(), &center_fmt).map_err(|e| e.to_string())?;
        ws_detail.write_with_format(excel_row, 1, row.specialty.label(), &center_fmt).map_err(|e| e.to_string())?;
        ws_detail.write_with_format(excel_row, 2, row.var_name.as_str(), &center_fmt).map_err(|e| e.to_string())?;
        ws_detail.write_with_format(excel_row, 3, &format!("{indent}{}", row.name), &text_fmt).map_err(|e| e.to_string())?;
        ws_detail.write_with_format(excel_row, 4, row.formula.as_str(), &text_fmt).map_err(|e| e.to_string())?;

        let f_formula_str = match parse_formula(&row.formula) {
            Ok(Some(ast)) => to_excel_formula(&ast, &var_cell_map).map(|s| format!("={s}"))
                .unwrap_or_else(|_| ev.expr_value.as_ref().map(|v| format!("{v}")).unwrap_or_else(|_| "0".into())),
            _ => "0".into(),
        };
        let mut f_formula = Formula::new(&f_formula_str);
        if let Ok(v) = ev.expr_value { f_formula = f_formula.set_result(format!("{v}")); }
        ws_detail.write_with_format(excel_row, 5, f_formula, &num_fmt).map_err(|e| e.to_string())?;

        let g_formula_str = match parse_formula(&row.count_expr) {
            Ok(Some(ast)) => to_excel_formula(&ast, &var_cell_map).map(|s| format!("={s}"))
                .unwrap_or_else(|_| ev.count_value.as_ref().map(|v| format!("{v}")).unwrap_or_else(|_| "1".into())),
            _ => "1".into(),
        };
        let mut g_formula = Formula::new(&g_formula_str);
        if let Ok(v) = ev.count_value { g_formula = g_formula.set_result(format!("{v}")); }
        ws_detail.write_with_format(excel_row, 6, g_formula, &num_fmt).map_err(|e| e.to_string())?;

        let mut h_formula = Formula::new(&format!("=ROUND({f_cell}*{g_cell},{})", doc.total_decimals));
        if let Ok(v) = ev.subtotal {
            h_formula = h_formula.set_result(format!("{v}"));
            let indented_name = format!("{indent}{}", row.name);
            *summary_items.entry((row.specialty.label().to_string(), indented_name, row.unit.clone())).or_insert(0.0) += v;
        }
        ws_detail.write_with_format(excel_row, 7, h_formula, &subtotal_fmt).map_err(|e| e.to_string())?;
        ws_detail.write_with_format(excel_row, 8, row.unit.as_str(), &center_fmt).map_err(|e| e.to_string())?;
        ws_detail.write_with_format(excel_row, 9, row.note.as_str(), &text_fmt).map_err(|e| e.to_string())?;

        var_cell_map.insert(ev.seq_label.clone(), h_cell.clone());
        let vn = row.var_name.trim();
        if !vn.is_empty() { var_cell_map.insert(vn.to_string(), h_cell); }
        excel_row += 1;
    }

    let detail_last_row = excel_row.max(3);

    ws_summary
        .merge_range(0, 0, 0, 4, &format!("{} - 工程量分类汇总表", doc.project_name), &title_fmt)
        .map_err(|e| e.to_string())?;
    ws_summary.set_row_height(0, 28).map_err(|e| e.to_string())?;

    let sum_headers = ["序号", "专业", "构件 / 项目名称", "合计工程量(动态关联)", "单位"];
    let sum_widths = [8.0, 14.0, 34.0, 22.0, 10.0];
    for (col, (h, w)) in sum_headers.iter().zip(sum_widths.iter()).enumerate() {
        ws_summary.set_column_width(col as u16, *w).map_err(|e| e.to_string())?;
        ws_summary.write_with_format(1, col as u16, *h, &header_fmt).map_err(|e| e.to_string())?;
    }

    let mut s_row: u32 = 2;
    for (idx, ((spec, name, unit), pre_sum)) in summary_items.iter().enumerate() {
        let r1 = s_row + 1;
        ws_summary.write_with_format(s_row, 0, (idx + 1) as i64, &center_fmt).map_err(|e| e.to_string())?;
        ws_summary.write_with_format(s_row, 1, spec.as_str(), &center_fmt).map_err(|e| e.to_string())?;
        ws_summary.write_with_format(s_row, 2, name.as_str(), &text_fmt).map_err(|e| e.to_string())?;
        let sumifs = format!(
            "=SUMIFS('树状工程量计算书'!$H$3:$H${detail_last_row},'树状工程量计算书'!$B$3:$B${detail_last_row},B{r1},'树状工程量计算书'!$D$3:$D${detail_last_row},C{r1},'树状工程量计算书'!$I$3:$I${detail_last_row},E{r1})"
        );
        let f_sum = Formula::new(&sumifs).set_result(format!("{pre_sum:.3}"));
        ws_summary.write_with_format(s_row, 3, f_sum, &subtotal_fmt).map_err(|e| e.to_string())?;
        ws_summary.write_with_format(s_row, 4, unit.as_str(), &center_fmt).map_err(|e| e.to_string())?;
        s_row += 1;
    }

    workbook.push_worksheet(ws_summary);
    workbook.push_worksheet(ws_detail);
    workbook.save(path).map_err(|e| format!("保存 Excel 失败: {e}"))?;
    Ok(())
}
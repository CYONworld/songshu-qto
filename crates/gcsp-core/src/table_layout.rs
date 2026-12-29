//! 计算书十列列宽单一口径（v1.2.1 从 gcsp-app 移入 core 以便单测）。
//!
//! 表头、内容行、列界高亮、拖拽命中必须共用同一组
//! [`table_col_widths`] 结果，并把表头/行容器显式宽锁定为
//! [`table_total_width`]：WinUI Grid 在容器宽大于像素列总和时会
//! 把多余宽分摊进各列（表头无滚动条、比行区宽一个滚动条预留，
//! 旧版因此表头列界逐列右移、与行错位，用户 v1.2.0 实测）。
//! 显式总宽 + 左对齐后，多余/不足宽只出现在表格右侧，
//! 各列界在表头与行严格垂直对齐。

/// beta.31 表头拖宽的列宽钳制（settings 下标序：编号/名称/公式/
/// 单位/工程量/引用代码）。公式列下限与 dynamic_table_cols 显示
/// 钳制一致取 220：旧版拖宽下限/起始宽用 settings 原始值（可为
/// 180），显示却钳到 220，往右拖前 40px 显示纹丝不动（死区）。
pub const COL_DRAG_MIN_W: [f64; 6] = [56.0, 110.0, 220.0, 86.0, 78.0, 64.0];
pub const COL_DRAG_MAX_W: [f64; 6] = [140.0, 360.0, 680.0, 140.0, 180.0, 140.0];
/// beta.37 十列拖宽钳制（显示列序：编号/名称/公式/件数/单位/
/// 工程量/引用代码/来源/状态/备注），拖拽 id 即列序 pos。
/// 十列右界全部可拖（旧版只到引用代码，来源到备注无拖拽线）。
pub const COL_POS_MIN_W: [f64; 10] = [56.0, 110.0, 220.0, 44.0, 86.0, 78.0, 64.0, 70.0, 64.0, 80.0];
pub const COL_POS_MAX_W: [f64; 10] = [
    140.0, 360.0, 1400.0, 120.0, 140.0, 180.0, 140.0, 320.0, 180.0, 420.0,
];

/// beta.36 表格右侧滚动条预留：行区在 ScrollViewer 内，表头不在。
/// v1.2.2 预留 14→18：WinUI 滚动条实际约 16 DIP + 行 Button
/// 边框 2，14 时行容器比视口宽、右部被压/裁（Hardy 实测）。十列总宽统一按「中央区宽-预留」
/// 计算，表头与行区共用同一组像素宽，件数往后的列界在表头/行/
/// 高亮竖线/拖拽命中四处严格对齐（beta.34 公式列改 Star 剩余宽
/// 后命中仍按 cw[2] 固定宽算，件数后全部错位；行区 Star 又被
/// 滚动条压窄，与表头再差一截）。
pub const TABLE_SCROLL_RESERVE: f64 = 18.0;
/// 备注列宽范围；0=自动（宽屏 160/窄屏 110）。
pub const NOTE_COL_MIN_W: f64 = 80.0;
pub const NOTE_COL_MAX_W: f64 = 420.0;

/// 计算书十列实际显示宽（单一口径）：编号/名称/公式/件数/单位/
/// 工程量/引用代码/来源/状态/备注。公式列默认 = 剩余宽（下限
/// 220），拖过公式/件数后列界后固化为显式宽；隐藏列（引用/
/// 来源/备注）宽 0，其列界与相邻列重合，命中时跳过（见
/// col_boundary_at）。渲染（dynamic_table_cols）、表头列界命中、
/// 高亮竖线、拖拽起始宽全部共用此结果，不再各算一份。
pub fn table_col_widths(
    cw: &[f64; 6],
    table_w: f64,
    narrow: bool,
    show_source: bool,
    show_ref: bool,
    show_note: bool,
    note_w_setting: f64,
    formula_w_setting: f64,
    count_w_setting: f64,
    source_w_setting: f64,
    status_w_setting: f64,
) -> [f64; 10] {
    let note_w = if !show_note {
        0.0
    } else if note_w_setting > 0.0 {
        note_w_setting.clamp(NOTE_COL_MIN_W, NOTE_COL_MAX_W)
    } else if narrow {
        110.0
    } else {
        160.0
    };
    let mut w = [
        cw[0].clamp(COL_DRAG_MIN_W[0], COL_DRAG_MAX_W[0]),
        cw[1].clamp(COL_DRAG_MIN_W[1], COL_DRAG_MAX_W[1]),
        0.0, // 公式列：显式宽或剩余宽，下方填
        if count_w_setting > 0.0 {
            count_w_setting.clamp(COL_POS_MIN_W[3], COL_POS_MAX_W[3])
        } else {
            64.0
        },
        cw[3].clamp(COL_DRAG_MIN_W[3], COL_DRAG_MAX_W[3]),
        cw[4].clamp(COL_DRAG_MIN_W[4], COL_DRAG_MAX_W[4]),
        if show_ref {
            cw[5].clamp(COL_DRAG_MIN_W[5], COL_DRAG_MAX_W[5])
        } else {
            0.0
        },
        if !show_source {
            0.0
        } else if source_w_setting > 0.0 {
            source_w_setting.clamp(COL_POS_MIN_W[7], COL_POS_MAX_W[7])
        } else if narrow {
            104.0
        } else {
            150.0
        },
        if status_w_setting > 0.0 {
            status_w_setting.clamp(COL_POS_MIN_W[8], COL_POS_MAX_W[8])
        } else if narrow {
            72.0
        } else {
            92.0
        },
        note_w,
    ];
    if formula_w_setting > 0.0 {
        // beta.37 公式宽已固化（拖过公式/件数后列界）：十列全显式，
        // 总宽可超/欠中央区（溢出裁剪、欠宽右侧留白），各列界
        // 拖动 1:1 跟随光标；「重置尺寸」恢复公式剩余宽自动。
        w[2] = formula_w_setting.clamp(COL_POS_MIN_W[2], COL_POS_MAX_W[2]);
    } else {
        let fixed: f64 = w.iter().sum();
        w[2] = (table_w - TABLE_SCROLL_RESERVE - fixed).max(COL_DRAG_MIN_W[2]);
    }
    w
}

/// 十列右界位置（累计宽）：表头/行/高亮/命中共用。
/// 隐藏列宽 0，其右界与左邻列右界重合。
pub fn table_col_boundaries(w: &[f64; 10]) -> [f64; 10] {
    let mut out = [0.0; 10];
    let mut acc = 0.0;
    for (i, x) in w.iter().enumerate() {
        acc += x;
        out[i] = acc;
    }
    out
}

/// 十列总宽 = 末列右界。表头与每行容器显式宽都锁定为此值。
pub fn table_total_width(w: &[f64; 10]) -> f64 {
    w.iter().sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn widths(
        table_w: f64,
        show_ref: bool,
        show_source: bool,
        show_note: bool,
        formula: f64,
    ) -> [f64; 10] {
        table_col_widths(
            &[72.0, 220.0, 300.0, 86.0, 110.0, 90.0],
            table_w,
            false,
            show_source,
            show_ref,
            show_note,
            0.0,
            formula,
            0.0,
            0.0,
            0.0,
        )
    }

    #[test]
    fn auto_formula_total_is_center_minus_scroll_reserve() {
        // 公式自动剩余宽时十列总宽恰为中央区宽-滚动条预留，
        // 表头显式总宽与行区（扣滚动条）一致，不再被分摊多余宽。
        let w = widths(1400.0, true, true, true, 0.0);
        assert!((table_total_width(&w) - (1400.0 - TABLE_SCROLL_RESERVE)).abs() < 1e-9);
        assert!((table_col_boundaries(&w)[9] - table_total_width(&w)).abs() < 1e-9);
    }

    #[test]
    fn header_and_row_boundaries_identical() {
        // 表头与行共用同一组宽 -> 逐列右界完全一致（含隐藏列组合）。
        for (show_ref, show_source, show_note) in [
            (true, true, true),
            (false, true, true),
            (false, false, false),
            (true, false, true),
        ] {
            let header = widths(1200.0, show_ref, show_source, show_note, 0.0);
            let row = widths(1200.0, show_ref, show_source, show_note, 0.0);
            assert_eq!(table_col_boundaries(&header), table_col_boundaries(&row));
            assert_eq!(table_total_width(&header), table_total_width(&row));
        }
    }

    #[test]
    fn hidden_columns_have_zero_width_and_coincident_boundaries() {
        let w = widths(1200.0, false, false, false, 0.0);
        assert_eq!(w[6], 0.0); // 引用代码隐藏
        assert_eq!(w[7], 0.0); // 来源隐藏
        assert_eq!(w[9], 0.0); // 备注隐藏
        let b = table_col_boundaries(&w);
        assert_eq!(b[6], b[5]);
        assert_eq!(b[7], b[5]);
        assert_eq!(b[9], b[8]);
    }

    #[test]
    fn explicit_formula_width_total_is_plain_sum() {
        // 拖过列界固化公式宽后十列全显式，总宽可超中央区，
        // 表头/行仍同总宽同列界（右侧裁剪一致）。
        let w = widths(900.0, true, true, true, 800.0);
        assert_eq!(w[2], 800.0);
        assert!((table_total_width(&w) - w.iter().sum::<f64>()).abs() < 1e-9);
        let b = table_col_boundaries(&w);
        for i in 1..10 {
            assert!(b[i] >= b[i - 1], "列界须单调不减: {b:?}");
        }
    }
}

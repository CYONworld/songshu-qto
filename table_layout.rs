//! 计算书十一列列宽单一口径（v1.2.1 从 gcsp-app 移入 core 以便单测；
//! beta.7 由十列改十一列新增「部位」列；beta.9 名称与部位互换）。
//!
//! 显示列序（11 列）：编号/项目名称/部位/计算公式/件数/单位/
//! 工程量/引用/来源/状态/备注。拖拽 id 即列序 pos，
//! [`COL_POS_MIN_W`]/[`COL_POS_MAX_W`] 下标即 pos；
//! [`COL_DRAG_MIN_W`]/[`COL_DRAG_MAX_W`] 是 settings 下标序
//! （编号/名称/公式/单位/工程量/引用代码六列的持久化宽），
//! 与 pos 不同序（部位/件数/来源/状态/备注宽单独存 settings），
//! 调用方切勿混用两种下标。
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
/// beta.7 十一列后此数组仍为 settings 六列口径，不随显示列序变。
pub const COL_DRAG_MIN_W: [f64; 6] = [56.0, 110.0, 220.0, 86.0, 78.0, 64.0];
pub const COL_DRAG_MAX_W: [f64; 6] = [140.0, 360.0, 680.0, 140.0, 180.0, 140.0];
/// 十一列拖宽钳制（显示列序：编号/名称/部位/公式/件数/单位/
/// 工程量/引用代码/来源/状态/备注，beta.9 名称 pos1/部位 pos2），
/// 拖拽 id 即列序 pos。十一列右界全部可拖（旧版只到引用代码，
/// 来源到备注无拖拽线）。部位列（pos 2）默认宽
/// [`LOCATION_COL_DEFAULT_W`]。钳制随字段走不随位置走：名称
/// 110–360、部位 64–320 与互换前一致，旧列宽设置按字段名
/// 存储（settings col_widths[1]=名称、location_col_width=部位），
/// 互换列序不需迁移、宽度不串列。
pub const COL_POS_MIN_W: [f64; 11] = [
    56.0, 110.0, 64.0, 220.0, 44.0, 86.0, 78.0, 64.0, 70.0, 64.0, 80.0,
];
pub const COL_POS_MAX_W: [f64; 11] = [
    140.0, 360.0, 320.0, 1400.0, 120.0, 140.0, 180.0, 140.0, 320.0, 180.0, 420.0,
];
/// 部位列默认宽（beta.7，settings 未拖过时）。
pub const LOCATION_COL_DEFAULT_W: f64 = 110.0;

/// beta.36 表格右侧滚动条预留：行区在 ScrollViewer 内，表头不在。
/// v1.2.2 预留 14→18：WinUI 滚动条实际约 16 DIP + 行 Button
/// 边框 2，14 时行容器比视口宽、右部被压/裁（Hardy 实测）。十一列总宽统一按「中央区宽-预留」
/// 计算，表头与行区共用同一组像素宽，件数往后的列界在表头/行/
/// 高亮竖线/拖拽命中四处严格对齐（beta.34 公式列改 Star 剩余宽
/// 后命中仍按固定宽算，件数后全部错位；行区 Star 又被
/// 滚动条压窄，与表头再差一截）。
pub const TABLE_SCROLL_RESERVE: f64 = 18.0;
/// 备注列宽范围；0=自动（宽屏 160/窄屏 110）。
pub const NOTE_COL_MIN_W: f64 = 80.0;
pub const NOTE_COL_MAX_W: f64 = 420.0;

/// 计算书十一列实际显示宽（单一口径）：编号/名称/部位/公式/件数/
/// 单位/工程量/引用代码/来源/状态/备注。公式列（pos 3）默认 =
/// 剩余宽（下限 220），拖过公式/件数后列界后固化为显式宽；
/// 隐藏列（部位/引用/来源/备注）宽 0，其列界与相邻列重合，
/// 命中时跳过（见 app col_boundary_at）。渲染
/// （dynamic_table_cols）、表头列界命中、高亮竖线、拖拽起始宽
/// 全部共用此结果，不再各算一份。
///
/// 参数：`cw` 为 settings 六列宽（编号/名称/公式/单位/工程量/
/// 引用）；其余 `*_w_setting` 为 0 表示未拖过、用默认宽；
/// `show_*` 为列显隐开关（部位可隐藏开关由 app 接 settings，
/// 语义同引用/来源/备注：隐藏即宽 0、公式列吸收剩余宽）。
/// beta.7 新增的 `show_location`/`location_w_setting` 追加在
/// 参数表尾部，前十一个参数位置与十列版一致，调用方只需在
/// 尾部补两参并把返回值改 `[f64; 11]`（公式列下标 2→3、
/// 末列下标 9→10，其余 pos 依次后移一位，见模块头列序）。
#[allow(clippy::too_many_arguments)]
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
    show_location: bool,
    location_w_setting: f64,
) -> [f64; 11] {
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
        // beta.9 pos1=项目名称（settings cw[1] 按字段存，旧宽不迁移）
        cw[1].clamp(COL_DRAG_MIN_W[1], COL_DRAG_MAX_W[1]),
        // pos2=部位（settings location_col_width 按字段存）
        if !show_location {
            0.0
        } else if location_w_setting > 0.0 {
            location_w_setting.clamp(COL_POS_MIN_W[2], COL_POS_MAX_W[2])
        } else {
            LOCATION_COL_DEFAULT_W
        },
        0.0, // 公式列：显式宽或剩余宽，下方填
        if count_w_setting > 0.0 {
            count_w_setting.clamp(COL_POS_MIN_W[4], COL_POS_MAX_W[4])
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
            source_w_setting.clamp(COL_POS_MIN_W[8], COL_POS_MAX_W[8])
        } else if narrow {
            104.0
        } else {
            150.0
        },
        if status_w_setting > 0.0 {
            status_w_setting.clamp(COL_POS_MIN_W[9], COL_POS_MAX_W[9])
        } else if narrow {
            72.0
        } else {
            92.0
        },
        note_w,
    ];
    if formula_w_setting > 0.0 {
        // beta.37 公式宽已固化（拖过公式/件数后列界）：十一列全显式，
        // 总宽可超/欠中央区（溢出裁剪、欠宽右侧留白），各列界
        // 拖动 1:1 跟随光标；「重置尺寸」恢复公式剩余宽自动。
        w[3] = formula_w_setting.clamp(COL_POS_MIN_W[3], COL_POS_MAX_W[3]);
    } else {
        let fixed: f64 = w.iter().sum();
        w[3] = (table_w - TABLE_SCROLL_RESERVE - fixed).max(COL_DRAG_MIN_W[2]);
    }
    w
}

/// 十一列右界位置（累计宽）：表头/行/高亮/命中共用。
/// 隐藏列宽 0，其右界与左邻列右界重合。
pub fn table_col_boundaries(w: &[f64; 11]) -> [f64; 11] {
    let mut out = [0.0; 11];
    let mut acc = 0.0;
    for (i, x) in w.iter().enumerate() {
        acc += x;
        out[i] = acc;
    }
    out
}

/// 十一列总宽 = 末列右界。表头与每行容器显式宽都锁定为此值。
pub fn table_total_width(w: &[f64; 11]) -> f64 {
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
    ) -> [f64; 11] {
        widths_loc(
            table_w,
            show_ref,
            show_source,
            show_note,
            formula,
            true,
            0.0,
        )
    }

    fn widths_loc(
        table_w: f64,
        show_ref: bool,
        show_source: bool,
        show_note: bool,
        formula: f64,
        show_location: bool,
        location_w: f64,
    ) -> [f64; 11] {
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
            show_location,
            location_w,
        )
    }

    #[test]
    fn eleven_columns_location_default_110() {
        // beta.9 列序：编号/名称/部位/公式/件数/单位/工程量/引用/来源/状态/备注
        let w = widths(1400.0, true, true, true, 0.0);
        assert_eq!(w.len(), 11);
        assert_eq!(w[0], 72.0, "编号");
        assert_eq!(w[1], 220.0, "项目名称（旧 settings 宽按字段保留）");
        assert_eq!(w[2], LOCATION_COL_DEFAULT_W, "部位默认 110");
        assert!(w[3] >= 220.0, "公式剩余宽");
        assert_eq!(w[4], 64.0, "件数");
        assert_eq!(w[5], 86.0, "单位");
        assert_eq!(w[6], 110.0, "工程量");
        assert_eq!(w[7], 90.0, "引用");
        assert_eq!(w[8], 150.0, "来源");
        assert_eq!(w[9], 92.0, "状态");
        assert_eq!(w[10], 160.0, "备注");
        // 拖过的部位宽钳制在 pos 钳制内
        assert_eq!(
            widths_loc(1400.0, true, true, true, 0.0, true, 200.0)[2],
            200.0
        );
        assert_eq!(
            widths_loc(1400.0, true, true, true, 0.0, true, 10.0)[2],
            COL_POS_MIN_W[2]
        );
        assert_eq!(
            widths_loc(1400.0, true, true, true, 0.0, true, 9999.0)[2],
            COL_POS_MAX_W[2]
        );
    }

    #[test]
    fn location_hidden_zero_width_formula_absorbs() {
        // 部位可隐藏：语义同引用/来源/备注——宽 0、列界与编号右界
        // 重合、公式列吸收剩余宽，总宽口径不变
        let shown = widths_loc(1400.0, true, true, true, 0.0, true, 0.0);
        let hidden = widths_loc(1400.0, true, true, true, 0.0, false, 0.0);
        assert_eq!(hidden[2], 0.0);
        assert_eq!(hidden[1], 220.0, "隐藏部位不影响名称宽");
        let b = table_col_boundaries(&hidden);
        assert_eq!(b[2], b[1], "隐藏部位列界与名称右界重合，命中跳过");
        assert!(
            (hidden[3] - shown[3] - LOCATION_COL_DEFAULT_W).abs() < 1e-9,
            "公式列吸收部位宽"
        );
        assert!((table_total_width(&hidden) - (1400.0 - TABLE_SCROLL_RESERVE)).abs() < 1e-9);
    }

    #[test]
    fn auto_formula_total_is_center_minus_scroll_reserve() {
        // 公式自动剩余宽时十一列总宽恰为中央区宽-滚动条预留，
        // 表头显式总宽与行区（扣滚动条）一致，不再被分摊多余宽。
        let w = widths(1400.0, true, true, true, 0.0);
        assert!((table_total_width(&w) - (1400.0 - TABLE_SCROLL_RESERVE)).abs() < 1e-9);
        assert!((table_col_boundaries(&w)[10] - table_total_width(&w)).abs() < 1e-9);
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
        assert_eq!(w[7], 0.0); // 引用代码隐藏
        assert_eq!(w[8], 0.0); // 来源隐藏
        assert_eq!(w[10], 0.0); // 备注隐藏
        let b = table_col_boundaries(&w);
        assert_eq!(b[7], b[6]);
        assert_eq!(b[8], b[6]);
        assert_eq!(b[10], b[9]);
    }

    #[test]
    fn explicit_formula_width_total_is_plain_sum() {
        // 拖过列界固化公式宽后十一列全显式，总宽可超中央区，
        // 表头/行仍同总宽同列界（右侧裁剪一致）。
        let w = widths(900.0, true, true, true, 800.0);
        assert_eq!(w[3], 800.0);
        assert!((table_total_width(&w) - w.iter().sum::<f64>()).abs() < 1e-9);
        let b = table_col_boundaries(&w);
        for i in 1..11 {
            assert!(b[i] >= b[i - 1], "列界须单调不减: {b:?}");
        }
    }
}

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod tray;

use gcsp_cad::{load_cad_file, render_cad_preview_png, CadDocument};
use gcsp_core::templates::WizardKind;
use gcsp_core::{evaluate_tree, formula, CalcRow, ProjectDoc, RowKind, Specialty};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;
use tray::AppSettings;
use windows_reactor::*;

#[derive(Clone, Copy, PartialEq, Eq)]
enum WorkspaceTab {
    TreeTable,
    Cad,
}

#[derive(Clone)]
enum AppMsg {
    InitTray,
    ToggleSettingsPanel,
    ToggleMinimizeToTray,
    ToggleDarkTheme,
    ToggleWizardPanel,
    ToggleHelpTip,
    SwitchTab(WorkspaceTab),
    SetDecimals(u8, u8),

    EditProjectName(String),
    NewProject,
    PickOpenProject,
    ProjectOpened(Result<(PathBuf, ProjectDoc), String>),
    SaveProject,
    PickSaveProject,
    ProjectSaved(Result<PathBuf, String>),
    PickExportXlsx,
    XlsxExported(Result<PathBuf, String>),

    // 树状全景表操作
    SelectRow(usize),
    ToggleGroupCollapse(usize),
    ExpandAllGroups(bool),
    FocusTreeBranch(Option<usize>),
    ToggleFocusOnly,

    EditName(String),
    EditVarName(String),
    EditFormula(String),
    EditCount(String),
    EditUnit(String),
    EditNote(String),
    SetEditSpecialty(Specialty),
    SetEditUnitQuick(&'static str),

    AddItemRow,
    AddGroupRow,
    PromoteLevel,
    DemoteLevel,
    DuplicateSelectedRow,
    MoveRowUp,
    MoveRowDown,
    DeleteSelectedRow,

    SelectWizard(WizardKind),
    EditWizardField(usize, String),
    ApplyWizardToTree,

    PickImportCad,
    CadLoaded(Result<CadDocument, String>),
    SetCadUnitMmToM(bool),
    ToggleCadLayer(String),
    CadZoom(f64),
    CadPan(f64, f64),
    CadResetView,
    ImportCadLayerLength(String),
    ImportCadClosedRegion(String, usize, bool),
    ImportCadBlockCount(String, String),
}

fn msg_project_name(s: Rc<str>) -> AppMsg { AppMsg::EditProjectName(s.to_string()) }
fn msg_edit_name(s: Rc<str>) -> AppMsg { AppMsg::EditName(s.to_string()) }
fn msg_edit_var_name(s: Rc<str>) -> AppMsg { AppMsg::EditVarName(s.to_string()) }
fn msg_edit_formula(s: Rc<str>) -> AppMsg { AppMsg::EditFormula(s.to_string()) }
fn msg_edit_count(s: Rc<str>) -> AppMsg { AppMsg::EditCount(s.to_string()) }
fn msg_edit_unit(s: Rc<str>) -> AppMsg { AppMsg::EditUnit(s.to_string()) }
fn msg_edit_note(s: Rc<str>) -> AppMsg { AppMsg::EditNote(s.to_string()) }
fn msg_wiz0(s: Rc<str>) -> AppMsg { AppMsg::EditWizardField(0, s.to_string()) }
fn msg_wiz1(s: Rc<str>) -> AppMsg { AppMsg::EditWizardField(1, s.to_string()) }
fn msg_wiz2(s: Rc<str>) -> AppMsg { AppMsg::EditWizardField(2, s.to_string()) }
fn msg_wiz3(s: Rc<str>) -> AppMsg { AppMsg::EditWizardField(3, s.to_string()) }
fn msg_wiz4(s: Rc<str>) -> AppMsg { AppMsg::EditWizardField(4, s.to_string()) }

struct ThemePalette {
    canvas_bg: Color,
    sidebar_bg: Color,
    surface_bg: Color,
    subtle_bg: Color,
    btn_bg: Color,
    row_even: Color,
    row_odd: Color,
    row_sel: Color,
    grp0_bg: Color,
    grp1_bg: Color,
    grp2_bg: Color,
    border: Color,
    accent: Color,
    accent_soft: Color,
    text_pri: Color,
    text_mut: Color,
    text_acc: Color,
}

impl ThemePalette {
    fn for_mode(is_dark: bool) -> Self {
        if is_dark {
            Self {
                canvas_bg: Color::argb(255, 19, 22, 28),
                sidebar_bg: Color::argb(255, 25, 29, 37),
                surface_bg: Color::argb(255, 32, 37, 47),
                subtle_bg: Color::argb(255, 38, 44, 56),
                btn_bg: Color::argb(255, 47, 54, 68),
                row_even: Color::argb(255, 32, 37, 47),
                row_odd: Color::argb(255, 36, 42, 53),
                row_sel: Color::argb(255, 27, 63, 102),
                grp0_bg: Color::argb(255, 39, 53, 76),
                grp1_bg: Color::argb(255, 42, 51, 68),
                grp2_bg: Color::argb(255, 38, 45, 59),
                border: Color::argb(255, 56, 65, 82),
                accent: Color::argb(255, 37, 99, 235),
                accent_soft: Color::argb(255, 59, 130, 246),
                text_pri: Color::argb(255, 238, 242, 248),
                text_mut: Color::argb(255, 152, 163, 182),
                text_acc: Color::argb(255, 96, 165, 250),
            }
        } else {
            Self {
                canvas_bg: Color::argb(255, 241, 245, 249),
                sidebar_bg: Color::argb(255, 234, 239, 246),
                surface_bg: Color::argb(255, 252, 253, 255),
                subtle_bg: Color::argb(255, 244, 247, 251),
                btn_bg: Color::argb(255, 238, 242, 247),
                row_even: Color::argb(255, 252, 253, 255),
                row_odd: Color::argb(255, 247, 249, 252),
                row_sel: Color::argb(255, 219, 234, 254),
                grp0_bg: Color::argb(255, 214, 228, 246),
                grp1_bg: Color::argb(255, 228, 237, 248),
                grp2_bg: Color::argb(255, 238, 243, 250),
                border: Color::argb(255, 218, 226, 236),
                accent: Color::argb(255, 37, 99, 235),
                accent_soft: Color::argb(255, 59, 130, 246),
                text_pri: Color::argb(255, 24, 32, 44),
                text_mut: Color::argb(255, 94, 108, 128),
                text_acc: Color::argb(255, 29, 78, 216),
            }
        }
    }
}

fn round_card(bg: Color, border: Color, pad: Thickness, radius: f64, inner: impl Into<View>) -> Grid {
    Grid::new().children((
        Border::new()
            .background(Brush::Solid(bg))
            .border_brush(Brush::Solid(border))
            .border_thickness(Thickness::uniform(1.0))
            .corner_radius(CornerRadius::uniform(radius)),
        StackPanel::new().margin(pad).children((inner.into(),)),
    ))
}

fn round_stretch(bg: Color, border: Color, pad: Thickness, radius: f64, inner: Grid) -> Grid {
    Grid::new().children((
        Border::new()
            .background(Brush::Solid(bg))
            .border_brush(Brush::Solid(border))
            .border_thickness(Thickness::uniform(1.0))
            .corner_radius(CornerRadius::uniform(radius)),
        inner.margin(pad),
    ))
}

fn btn_txt(label: &str, color: Color) -> TextBlock {
    TextBlock::new().text(label).foreground(Brush::Solid(color))
}

struct DraftRow {
    specialty: Specialty,
    var_name: String,
    name: String,
    formula: String,
    count_expr: String,
    unit: String,
    note: String,
}

impl Default for DraftRow {
    fn default() -> Self {
        Self {
            specialty: Specialty::Civil,
            var_name: String::new(),
            name: String::new(),
            formula: String::new(),
            count_expr: "1".into(),
            unit: "m³".into(),
            note: String::new(),
        }
    }
}

struct GcspApp {
    settings: AppSettings,
    show_settings: bool,
    show_help: bool,
    tab: WorkspaceTab,
    doc: ProjectDoc,
    selected_row_idx: Option<usize>,
    focus_group_idx: Option<usize>,
    focus_only: bool,
    current_file: Option<PathBuf>,
    draft: DraftRow,
    status_text: String,

    wizard_kind: WizardKind,
    wizard_vals: [String; 5],

    cad_doc: Option<CadDocument>,
    cad_mm_to_m: bool,
    cad_zoom: f64,
    cad_pan_x: f64,
    cad_pan_y: f64,
    cad_preview_path: Option<PathBuf>,
    cad_render_seq: u64,
}

impl GcspApp {
    fn load_row_into_draft(&mut self, row_idx: usize) {
        if let Some(row) = self.doc.rows.get(row_idx).cloned() {
            self.draft = DraftRow {
                specialty: row.specialty,
                var_name: row.var_name,
                name: row.name,
                formula: row.formula,
                count_expr: row.count_expr,
                unit: row.unit,
                note: row.note,
            };
        }
    }

    fn sync_draft_to_selected_row(&mut self) {
        if let Some(idx) = self.selected_row_idx {
            if let Some(existing) = self.doc.rows.get(idx).cloned() {
                self.doc.rows[idx] = CalcRow {
                    kind: existing.kind,
                    level: existing.level,
                    collapsed: existing.collapsed,
                    specialty: self.draft.specialty,
                    var_name: self.draft.var_name.trim().to_string(),
                    name: self.draft.name.clone(),
                    formula: self.draft.formula.clone(),
                    count_expr: self.draft.count_expr.clone(),
                    unit: self.draft.unit.clone(),
                    note: self.draft.note.clone(),
                };
            }
        }
    }

    fn target_insert_pos_and_level(&self) -> (usize, u8, Specialty) {
        if let Some(idx) = self.selected_row_idx.filter(|&i| i < self.doc.rows.len()) {
            let r = &self.doc.rows[idx];
            if r.kind == RowKind::Group {
                ((idx + 1).min(self.doc.rows.len()), (r.level + 1).min(3), r.specialty)
            } else {
                ((idx + 1).min(self.doc.rows.len()), r.level, r.specialty)
            }
        } else {
            (self.doc.rows.len(), 1, Specialty::Civil)
        }
    }

    fn branch_range(&self, g_idx: usize) -> std::ops::Range<usize> {
        let n = self.doc.rows.len();
        if g_idx >= n {
            return 0..n;
        }
        let g_lvl = self.doc.rows[g_idx].level;
        let mut end = g_idx + 1;
        while end < n && self.doc.rows[end].level > g_lvl {
            end += 1;
        }
        g_idx..end
    }

    fn load_wizard_defaults(&mut self, kind: WizardKind) {
        self.wizard_kind = kind;
        let f = kind.fields();
        self.wizard_vals = [
            f[0].1.to_string(),
            f[1].1.to_string(),
            f[2].1.to_string(),
            f[3].1.to_string(),
            f[4].1.to_string(),
        ];
    }

    fn preview_draft(&self) -> String {
        if let Some(idx) = self.selected_row_idx {
            if let Some(row) = self.doc.rows.get(idx) {
                if row.kind == RowKind::Group {
                    return format!("当前选中【分组节点 (第{}级)】：修改名称可直接改分组标题，点「+ 新增算量行」会在其下增加子项", row.level + 1);
                }
            }
        }
        let cleaned = match formula::preprocess_formula(&self.draft.formula) {
            Ok(s) => s,
            Err(e) => return format!("语法提示: {e}"),
        };
        if cleaned.is_empty() && self.draft.name.trim().is_empty() {
            return "提示：点击任意行直接在下方修改，小计与各上级分组汇总实时同步更新".into();
        }
        let evals = evaluate_tree(&self.doc);
        if let Some(idx) = self.selected_row_idx {
            if let Some(ev) = evals.get(idx) {
                return match (&ev.expr_value, &ev.subtotal) {
                    (Ok(expr_v), Ok(sub_v)) => {
                        format!("纯算式: {cleaned}   |   单件 = {expr_v:.4}   小计 = {sub_v:.3} {}", self.draft.unit)
                    }
                    (Err(e), _) => format!("公式提示: {e}"),
                    (_, Err(e)) => format!("计算提示: {e}"),
                };
            }
        }
        String::new()
    }

    fn rerender_cad_preview(&mut self) {
        let Some(ref cad) = self.cad_doc else { return };
        if let Some(old) = self.cad_preview_path.take() {
            let _ = std::fs::remove_file(old);
        }
        self.cad_render_seq += 1;
        let cache_dir = std::env::temp_dir().join("gcsp_cad_cache");
        let _ = std::fs::create_dir_all(&cache_dir);
        let out_png = cache_dir.join(format!("cad_preview_{}.png", self.cad_render_seq));
        if let Err(e) = render_cad_preview_png(cad, &out_png, 920, 560, self.cad_zoom, self.cad_pan_x, self.cad_pan_y) {
            self.status_text = e;
        } else {
            self.cad_preview_path = Some(out_png);
        }
    }

    fn cad_scale_len(&self) -> f64 {
        if self.cad_mm_to_m { 0.001 } else { 1.0 }
    }
}

impl Component for GcspApp {
    type Input = ();
    type Message = AppMsg;

    fn create(_input: &(), context: &ComponentContext<Self>) -> Self {
        let settings = tray::load_settings();
        context.spawn_background(|_| {
            std::thread::sleep(std::time::Duration::from_millis(600));
            AppMsg::InitTray
        });
        let mut app = Self {
            settings,
            show_settings: false,
            show_help: false,
            tab: WorkspaceTab::TreeTable,
            doc: ProjectDoc::default(),
            selected_row_idx: Some(3),
            focus_group_idx: None,
            focus_only: false,
            current_file: None,
            draft: DraftRow::default(),
            status_text: "全景树状大表模式：所有分部数据一目了然，对量不用来回切表".into(),
            wizard_kind: WizardKind::PitEarthwork,
            wizard_vals: Default::default(),
            cad_doc: None,
            cad_mm_to_m: true,
            cad_zoom: 1.0,
            cad_pan_x: 0.0,
            cad_pan_y: 0.0,
            cad_preview_path: None,
            cad_render_seq: 0,
        };
        app.load_row_into_draft(3);
        app.load_wizard_defaults(WizardKind::PitEarthwork);
        app
    }

    fn update(&mut self, message: AppMsg, context: &ComponentContext<Self>) {
        match message {
            AppMsg::InitTray => {
                tray::install_tray_hook_on_ui();
            }
            AppMsg::ToggleSettingsPanel => {
                self.show_settings = !self.show_settings;
            }
            AppMsg::ToggleMinimizeToTray => {
                self.settings.minimize_to_tray = !self.settings.minimize_to_tray;
                tray::save_settings(&self.settings);
                self.status_text = if self.settings.minimize_to_tray {
                    "设置已保存：关闭窗口时将最小化到右下角系统托盘".into()
                } else {
                    "设置已保存：关闭窗口时将直接退出程序".into()
                };
            }
            AppMsg::ToggleDarkTheme => {
                self.settings.is_dark = !self.settings.is_dark;
                tray::save_settings(&self.settings);
            }
            AppMsg::ToggleWizardPanel => {
                self.settings.show_wizard = !self.settings.show_wizard;
                tray::save_settings(&self.settings);
            }
            AppMsg::ToggleHelpTip => { self.show_help = !self.show_help; }
            AppMsg::SwitchTab(t) => { self.tab = t; }
            AppMsg::SetDecimals(expr_d, total_d) => {
                self.doc.expr_decimals = expr_d;
                self.doc.total_decimals = total_d;
                self.status_text = format!("精度已设为：算式保留 {expr_d} 位，小计保留 {total_d} 位");
            }
            AppMsg::EditProjectName(s) => { self.doc.project_name = s; }

            AppMsg::NewProject => {
                self.doc = ProjectDoc {
                    project_name: "新建工程项目".into(),
                    expr_decimals: self.doc.expr_decimals,
                    total_decimals: self.doc.total_decimals,
                    rows: vec![
                        CalcRow::group(0, Specialty::Civil, "1#楼工程"),
                        CalcRow::group(1, Specialty::Civil, "一、土建工程"),
                        CalcRow::item(2, Specialty::Civil, "V1", "现浇基础混凝土", "2.0*2.0*0.4", "1", "m³", ""),
                    ],
                };
                self.selected_row_idx = Some(2);
                self.focus_group_idx = None;
                self.focus_only = false;
                self.current_file = None;
                self.load_row_into_draft(2);
                self.tab = WorkspaceTab::TreeTable;
                self.status_text = "已新建空白树状工程".into();
            }
            AppMsg::PickOpenProject => {
                context.spawn_background(|_| {
                    let picked = rfd::FileDialog::new()
                        .set_title("打开工程算盘文件")
                        .add_filter("工程算盘文件", &["gcsp", "json"])
                        .pick_file();
                    match picked {
                        Some(path) => match std::fs::read_to_string(&path) {
                            Ok(txt) => match ProjectDoc::from_json_str(&txt) {
                                Ok(doc) => AppMsg::ProjectOpened(Ok((path, doc))),
                                Err(e) => AppMsg::ProjectOpened(Err(e)),
                            },
                            Err(e) => AppMsg::ProjectOpened(Err(format!("读取失败: {e}"))),
                        },
                        None => AppMsg::ProjectOpened(Err("已取消打开".into())),
                    }
                });
            }
            AppMsg::ProjectOpened(Ok((path, doc))) => {
                self.doc = doc;
                self.focus_group_idx = None;
                self.focus_only = false;
                self.selected_row_idx = if self.doc.rows.is_empty() { None } else { Some(0) };
                if let Some(i) = self.selected_row_idx { self.load_row_into_draft(i); }
                self.current_file = Some(path.clone());
                self.tab = WorkspaceTab::TreeTable;
                self.status_text = format!("已打开: {}", path.display());
            }
            AppMsg::ProjectOpened(Err(e)) => self.status_text = e,
            AppMsg::SaveProject => {
                if let Some(path) = self.current_file.clone() {
                    if let Ok(json) = serde_json::to_string_pretty(&self.doc) {
                        match std::fs::write(&path, json) {
                            Ok(_) => self.status_text = format!("已保存: {}", path.display()),
                            Err(e) => self.status_text = format!("保存失败: {e}"),
                        }
                    }
                } else {
                    self.update(AppMsg::PickSaveProject, context);
                }
            }
            AppMsg::PickSaveProject => {
                let json = serde_json::to_string_pretty(&self.doc).unwrap_or_default();
                let default_fn = format!("{}.gcsp", self.doc.project_name);
                context.spawn_background(move |_| {
                    let picked = rfd::FileDialog::new()
                        .set_title("保存工程算盘文件")
                        .add_filter("工程算盘文件", &["gcsp"])
                        .set_file_name(&default_fn)
                        .save_file();
                    match picked {
                        Some(path) => match std::fs::write(&path, json) {
                            Ok(_) => AppMsg::ProjectSaved(Ok(path)),
                            Err(e) => AppMsg::ProjectSaved(Err(format!("保存失败: {e}"))),
                        },
                        None => AppMsg::ProjectSaved(Err("已取消保存".into())),
                    }
                });
            }
            AppMsg::ProjectSaved(Ok(path)) => {
                self.current_file = Some(path.clone());
                self.status_text = format!("工程已保存至: {}", path.display());
            }
            AppMsg::ProjectSaved(Err(e)) => self.status_text = e,
            AppMsg::PickExportXlsx => {
                let doc_clone = self.doc.clone();
                context.spawn_background(move |_| {
                    let picked = rfd::FileDialog::new()
                        .set_title("导出树状全景 Excel 计算书")
                        .add_filter("Excel 工作簿", &["xlsx"])
                        .set_file_name(format!("{}.xlsx", doc_clone.project_name))
                        .save_file();
                    match picked {
                        Some(path) => match gcsp_export::export_to_xlsx(&doc_clone, &path) {
                            Ok(_) => AppMsg::XlsxExported(Ok(path)),
                            Err(e) => AppMsg::XlsxExported(Err(e)),
                        },
                        None => AppMsg::XlsxExported(Err("已取消导出".into())),
                    }
                });
            }
            AppMsg::XlsxExported(Ok(path)) => {
                self.status_text = format!("Excel 已导出(整张树状计算书+真公式): {}", path.display());
            }
            AppMsg::XlsxExported(Err(e)) => self.status_text = e,

            // 树状表格操作
            AppMsg::SelectRow(idx) => {
                if idx < self.doc.rows.len() {
                    self.selected_row_idx = Some(idx);
                    self.load_row_into_draft(idx);
                }
            }
            AppMsg::ToggleGroupCollapse(idx) => {
                if let Some(r) = self.doc.rows.get_mut(idx) {
                    if r.kind == RowKind::Group {
                        r.collapsed = !r.collapsed;
                    }
                }
            }
            AppMsg::ExpandAllGroups(expand) => {
                for r in &mut self.doc.rows {
                    if r.kind == RowKind::Group {
                        r.collapsed = !expand;
                    }
                }
            }
            AppMsg::FocusTreeBranch(opt_idx) => {
                self.focus_group_idx = opt_idx;
                if let Some(idx) = opt_idx {
                    self.selected_row_idx = Some(idx);
                    self.load_row_into_draft(idx);
                    if let Some(r) = self.doc.rows.get_mut(idx) {
                        r.collapsed = false;
                    }
                } else {
                    self.focus_only = false;
                }
                self.tab = WorkspaceTab::TreeTable;
            }
            AppMsg::ToggleFocusOnly => {
                if self.focus_group_idx.is_some() {
                    self.focus_only = !self.focus_only;
                } else {
                    self.focus_only = false;
                }
            }

            AppMsg::EditName(s) => { self.draft.name = s; self.sync_draft_to_selected_row(); }
            AppMsg::EditVarName(s) => { self.draft.var_name = s; self.sync_draft_to_selected_row(); }
            AppMsg::EditFormula(s) => { self.draft.formula = s; self.sync_draft_to_selected_row(); }
            AppMsg::EditCount(s) => { self.draft.count_expr = s; self.sync_draft_to_selected_row(); }
            AppMsg::EditUnit(s) => { self.draft.unit = s; self.sync_draft_to_selected_row(); }
            AppMsg::EditNote(s) => { self.draft.note = s; self.sync_draft_to_selected_row(); }
            AppMsg::SetEditSpecialty(sp) => { self.draft.specialty = sp; self.sync_draft_to_selected_row(); }
            AppMsg::SetEditUnitQuick(u) => { self.draft.unit = u.to_string(); self.sync_draft_to_selected_row(); }

            AppMsg::AddItemRow => {
                let (pos, lvl, spec) = self.target_insert_pos_and_level();
                let u = match spec {
                    Specialty::Mep => "m",
                    Specialty::Rebar => "kg",
                    Specialty::Decoration => "m²",
                    Specialty::Civil => "m³",
                };
                self.doc.rows.insert(pos, CalcRow::item(lvl, spec, "", "新算量项目", "1.0 * 1.0", "1", u, ""));
                self.selected_row_idx = Some(pos);
                self.load_row_into_draft(pos);
                self.status_text = "已插入新算量行，直接在下方改名称和算式即可实时计算".into();
            }
            AppMsg::AddGroupRow => {
                let (pos, lvl, spec) = if let Some(idx) = self.selected_row_idx.filter(|&i| i < self.doc.rows.len()) {
                    let r = &self.doc.rows[idx];
                    if r.kind == RowKind::Group {
                        (self.branch_range(idx).end, (r.level + 1).min(3), r.specialty)
                    } else {
                        ((idx + 1).min(self.doc.rows.len()), r.level, r.specialty)
                    }
                } else {
                    (self.doc.rows.len(), 0, Specialty::Civil)
                };
                self.doc.rows.insert(pos, CalcRow::group(lvl, spec, "新建分部节点"));
                self.selected_row_idx = Some(pos);
                self.load_row_into_draft(pos);
                self.status_text = "已新增树状分组节点（可用 ←升级 / →降级 调整层级）".into();
            }
            AppMsg::PromoteLevel => {
                if let Some(idx) = self.selected_row_idx.filter(|&i| i < self.doc.rows.len()) {
                    if self.doc.rows[idx].level > 0 {
                        self.doc.rows[idx].level -= 1;
                    }
                }
            }
            AppMsg::DemoteLevel => {
                if let Some(idx) = self.selected_row_idx.filter(|&i| i < self.doc.rows.len()) {
                    if self.doc.rows[idx].level < 3 {
                        self.doc.rows[idx].level += 1;
                    }
                }
            }
            AppMsg::DuplicateSelectedRow => {
                if let Some(idx) = self.selected_row_idx.filter(|&i| i < self.doc.rows.len()) {
                    let mut copy = self.doc.rows[idx].clone();
                    copy.var_name.clear();
                    self.doc.rows.insert(idx + 1, copy);
                    self.selected_row_idx = Some(idx + 1);
                    self.load_row_into_draft(idx + 1);
                }
            }
            AppMsg::MoveRowUp => {
                if let Some(idx) = self.selected_row_idx.filter(|&i| i > 0 && i < self.doc.rows.len()) {
                    self.doc.rows.swap(idx, idx - 1);
                    self.selected_row_idx = Some(idx - 1);
                    self.load_row_into_draft(idx - 1);
                }
            }
            AppMsg::MoveRowDown => {
                if let Some(idx) = self.selected_row_idx.filter(|&i| i + 1 < self.doc.rows.len()) {
                    self.doc.rows.swap(idx, idx + 1);
                    self.selected_row_idx = Some(idx + 1);
                    self.load_row_into_draft(idx + 1);
                }
            }
            AppMsg::DeleteSelectedRow => {
                if let Some(idx) = self.selected_row_idx.filter(|&i| i < self.doc.rows.len()) {
                    self.doc.rows.remove(idx);
                    if self.focus_group_idx == Some(idx) {
                        self.focus_group_idx = None;
                        self.focus_only = false;
                    }
                    let len = self.doc.rows.len();
                    self.selected_row_idx = if len == 0 { None } else { Some(idx.min(len - 1)) };
                    if let Some(ni) = self.selected_row_idx { self.load_row_into_draft(ni); }
                    self.status_text = "已删除选中行".into();
                }
            }

            AppMsg::SelectWizard(kind) => { self.load_wizard_defaults(kind); }
            AppMsg::EditWizardField(idx, val) => {
                if idx < 5 { self.wizard_vals[idx] = val; }
            }
            AppMsg::ApplyWizardToTree => {
                let (mut pos, lvl, _) = self.target_insert_pos_and_level();
                let rows = self.wizard_kind.build_rows(lvl, &self.wizard_vals);
                let cnt = rows.len();
                for r in rows {
                    self.doc.rows.insert(pos, r);
                    pos += 1;
                }
                let last = pos.saturating_sub(1);
                self.selected_row_idx = Some(last);
                self.load_row_into_draft(last);
                self.status_text = format!("已根据【{}】生成并插入 {cnt} 行到树状大表！", self.wizard_kind.title());
            }

            AppMsg::PickImportCad => {
                self.status_text = "正在打开图纸选择框...".into();
                context.spawn_background(|_| {
                    let picked = rfd::FileDialog::new()
                        .set_title("导入 AutoCAD / 天正图纸 (.dwg / .dxf)")
                        .add_filter("CAD 图纸", &["dwg", "dxf"])
                        .pick_file();
                    match picked {
                        Some(path) => AppMsg::CadLoaded(load_cad_file(&path)),
                        None => AppMsg::CadLoaded(Err("已取消导入图纸".into())),
                    }
                });
            }
            AppMsg::CadLoaded(Ok(cad)) => {
                let note = cad.note.clone();
                let lc = cad.layers.len();
                let pc = cad.primitives.len();
                self.cad_doc = Some(cad);
                self.cad_zoom = 1.0; self.cad_pan_x = 0.0; self.cad_pan_y = 0.0;
                self.tab = WorkspaceTab::Cad;
                self.rerender_cad_preview();
                self.status_text = format!("{note} | {lc} 个图层, {pc} 个图元");
            }
            AppMsg::CadLoaded(Err(e)) => { self.status_text = e; }
            AppMsg::SetCadUnitMmToM(mm_to_m) => { self.cad_mm_to_m = mm_to_m; }
            AppMsg::ToggleCadLayer(layer_name) => {
                if let Some(ref mut cad) = self.cad_doc {
                    if let Some(l) = cad.layers.get_mut(&layer_name) { l.visible = !l.visible; }
                }
                self.rerender_cad_preview();
            }
            AppMsg::CadZoom(factor) => {
                self.cad_zoom = (self.cad_zoom * factor).clamp(0.25, 20.0);
                self.rerender_cad_preview();
            }
            AppMsg::CadPan(dx, dy) => {
                self.cad_pan_x += dx / self.cad_zoom;
                self.cad_pan_y += dy / self.cad_zoom;
                self.rerender_cad_preview();
            }
            AppMsg::CadResetView => {
                self.cad_zoom = 1.0; self.cad_pan_x = 0.0; self.cad_pan_y = 0.0;
                self.rerender_cad_preview();
            }
            AppMsg::ImportCadLayerLength(layer_name) => {
                let scale = self.cad_scale_len();
                let info = self.cad_doc.as_ref().and_then(|c| c.layers.get(&layer_name))
                    .map(|l| (l.total_length_raw * scale, l.entity_count));
                if let Some((len_m, cnt)) = info {
                    let (pos, lvl, spec) = self.target_insert_pos_and_level();
                    self.doc.rows.insert(pos, CalcRow::item(
                        lvl, spec, "", format!("CAD图层[{layer_name}]线长"),
                        format!("{len_m:.3}[图层{layer_name}共{cnt}根线]"), "1", "m", "CAD提取",
                    ));
                    self.selected_row_idx = Some(pos);
                    self.load_row_into_draft(pos);
                    self.status_text = format!("已提取图层 [{layer_name}] 长度 {len_m:.3} m 到大表！");
                }
            }
            AppMsg::ImportCadClosedRegion(layer_name, reg_idx, deco_combo) => {
                let scale = self.cad_scale_len();
                let reg = self.cad_doc.as_ref().and_then(|c| c.layers.get(&layer_name))
                    .and_then(|l| l.closed_regions.get(reg_idx))
                    .map(|r| (r.area_raw * scale * scale, r.perimeter_raw * scale));
                if let Some((area_m2, peri_m)) = reg {
                    let (mut pos, lvl, spec) = self.target_insert_pos_and_level();
                    if deco_combo {
                        self.doc.rows.insert(pos, CalcRow::item(lvl, Specialty::Decoration, "", format!("房间地面({layer_name}#{})", reg_idx + 1), format!("{area_m2:.3}[CAD闭合面积]"), "1", "m²", "CAD房间三件套"));
                        pos += 1;
                        self.doc.rows.insert(pos, CalcRow::item(lvl, Specialty::Decoration, "", format!("房间踢脚线({layer_name}#{})", reg_idx + 1), format!("{peri_m:.3}[CAD闭合周长] - 0.9[扣门]"), "0.15[150高]", "m²", "CAD房间三件套"));
                        pos += 1;
                        self.doc.rows.insert(pos, CalcRow::item(lvl, Specialty::Decoration, "", format!("房间墙面涂料({layer_name}#{})", reg_idx + 1), format!("{peri_m:.3}[周长]*2.8[净高] - 0.9*2.1[门] - 1.8*1.5[窗]"), "1", "m²", "CAD房间三件套"));
                        self.selected_row_idx = Some(pos);
                    } else {
                        self.doc.rows.insert(pos, CalcRow::item(lvl, spec, "", format!("闭合面积({layer_name}#{})", reg_idx + 1), format!("{area_m2:.3}[CAD闭合面积,周长{peri_m:.2}m]"), "1", "m²", "CAD闭合提取"));
                        self.selected_row_idx = Some(pos);
                    }
                    self.status_text = format!("已提取闭合面积 {area_m2:.2} m² 到大表！");
                }
            }
            AppMsg::ImportCadBlockCount(layer_name, block_name) => {
                let cnt = self.cad_doc.as_ref().and_then(|c| c.layers.get(&layer_name))
                    .and_then(|l| l.block_counts.get(&block_name)).copied();
                if let Some(n) = cnt {
                    let (pos, lvl, spec) = self.target_insert_pos_and_level();
                    self.doc.rows.insert(pos, CalcRow::item(
                        lvl, spec, "", format!("图块[{block_name}]"),
                        format!("{n}[图层{layer_name}自动计数]"), "1", "个", "CAD图块统计",
                    ));
                    self.selected_row_idx = Some(pos);
                    self.load_row_into_draft(pos);
                    self.status_text = format!("已提取图块 [{block_name}] 数量 {n} 个！");
                }
            }
        }
    }

    fn view(&self, _input: &(), context: &mut ViewContext<Self>) -> View {
        let pal = ThemePalette::for_mode(self.settings.is_dark);
        let fg_pri = Brush::Solid(pal.text_pri);
        let fg_mut = Brush::Solid(pal.text_mut);
        let fg_acc = Brush::Solid(pal.text_acc);
        let white = Color::argb(255, 255, 255, 255);
        let rad = CornerRadius::uniform(6.0);
        let evals = evaluate_tree(&self.doc);

        // 1. 顶部现代通栏
        let top_bar = round_card(
            pal.surface_bg,
            pal.border,
            Thickness::new(12.0, 8.0, 12.0, 8.0),
            10.0,
            Grid::new()
                .columns([GridLength::Auto, GridLength::Star(1.0), GridLength::Auto])
                .column_spacing(12.0)
                .children((
                    StackPanel::new().orientation(Orientation::Horizontal).spacing(6.0).grid_column(0).children((
                        Button::new().corner_radius(rad).background(Brush::Solid(pal.btn_bg)).content(btn_txt("新建工程", pal.text_pri)).on_click(context.message(AppMsg::NewProject)),
                        Button::new().corner_radius(rad).background(Brush::Solid(pal.btn_bg)).content(btn_txt("打开", pal.text_pri)).on_click(context.message(AppMsg::PickOpenProject)),
                        Button::new().corner_radius(rad).background(Brush::Solid(pal.btn_bg)).content(btn_txt("保存", pal.text_pri)).on_click(context.message(AppMsg::SaveProject)),
                        Button::new().corner_radius(rad).background(Brush::Solid(pal.accent)).content(btn_txt("导出 Excel (.xlsx)", white)).on_click(context.message(AppMsg::PickExportXlsx)),
                    )),
                    StackPanel::new().orientation(Orientation::Horizontal).spacing(6.0).grid_column(1).children((
                        Button::new()
                            .corner_radius(rad)
                            .background(Brush::Solid(if self.tab == WorkspaceTab::TreeTable { pal.accent } else { pal.btn_bg }))
                            .content(btn_txt("树状全景算量表", if self.tab == WorkspaceTab::TreeTable { white } else { pal.text_pri }))
                            .on_click(context.message(AppMsg::SwitchTab(WorkspaceTab::TreeTable))),
                        Button::new()
                            .corner_radius(rad)
                            .background(Brush::Solid(if self.tab == WorkspaceTab::Cad { pal.accent } else { pal.btn_bg }))
                            .content(btn_txt("CAD 图纸取量", if self.tab == WorkspaceTab::Cad { white } else { pal.text_pri }))
                            .on_click(context.message(AppMsg::SwitchTab(WorkspaceTab::Cad))),
                        Button::new()
                            .corner_radius(rad)
                            .background(Brush::Solid(pal.btn_bg))
                            .content(btn_txt("导入 DWG/DXF", pal.text_pri))
                            .on_click(context.message(AppMsg::PickImportCad)),
                    )),
                    StackPanel::new().orientation(Orientation::Horizontal).spacing(6.0).grid_column(2).children((
                        Button::new()
                            .corner_radius(rad)
                            .background(Brush::Solid(if self.settings.show_wizard { pal.accent_soft } else { pal.btn_bg }))
                            .content(btn_txt(if self.settings.show_wizard { "隐藏公式向导" } else { "公式向导" }, if self.settings.show_wizard { white } else { pal.text_pri }))
                            .on_click(context.message(AppMsg::ToggleWizardPanel)),
                        Button::new()
                            .corner_radius(rad)
                            .background(Brush::Solid(if self.show_settings { pal.accent } else { pal.btn_bg }))
                            .content(btn_txt("⚙ 设置", if self.show_settings { white } else { pal.text_pri }))
                            .on_click(context.message(AppMsg::ToggleSettingsPanel)),
                    )),
                )),
        )
        .grid_row(0);

        // 1.5 设置面板（关闭最小化托盘 + 主题 + 小数位精度）
        let settings_bar = if self.show_settings {
            round_card(
                pal.grp1_bg,
                pal.accent_soft,
                Thickness::new(14.0, 10.0, 14.0, 10.0),
                10.0,
                StackPanel::new().orientation(Orientation::Horizontal).spacing(14.0).children((
                    Button::new()
                        .corner_radius(rad)
                        .background(Brush::Solid(if self.settings.minimize_to_tray { pal.accent } else { pal.btn_bg }))
                        .content(btn_txt(
                            if self.settings.minimize_to_tray { "☑ 关闭应用时最小化到系统托盘" } else { "☐ 关闭应用时最小化到系统托盘" },
                            if self.settings.minimize_to_tray { white } else { pal.text_pri },
                        ))
                        .on_click(context.message(AppMsg::ToggleMinimizeToTray)),
                    Button::new()
                        .corner_radius(rad)
                        .background(Brush::Solid(pal.btn_bg))
                        .content(btn_txt(if self.settings.is_dark { "外观：护眼深色（点此切浅色）" } else { "外观：柔和浅色（点此切深色）" }, pal.text_pri))
                        .on_click(context.message(AppMsg::ToggleDarkTheme)),
                    Button::new()
                        .corner_radius(rad)
                        .background(Brush::Solid(if self.doc.total_decimals == 3 { pal.accent_soft } else { pal.btn_bg }))
                        .content(btn_txt("小计保留 3 位小数", if self.doc.total_decimals == 3 { white } else { pal.text_pri }))
                        .on_click(context.message(AppMsg::SetDecimals(4, 3))),
                    Button::new()
                        .corner_radius(rad)
                        .background(Brush::Solid(if self.doc.total_decimals == 2 { pal.accent_soft } else { pal.btn_bg }))
                        .content(btn_txt("小计保留 2 位小数", if self.doc.total_decimals == 2 { white } else { pal.text_pri }))
                        .on_click(context.message(AppMsg::SetDecimals(4, 2))),
                )),
            )
        } else {
            Grid::new()
        }
        .grid_row(1);

        // 2. 左侧：工程树状目录（点击可定位/聚焦分支，默认全景展示所有数据）
        let mut tree_nav_btns: Vec<View> = vec![
            Button::new()
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .horizontal_content_alignment(HorizontalAlignment::Stretch)
                .corner_radius(CornerRadius::uniform(7.0))
                .background(Brush::Solid(if self.focus_group_idx.is_none() { pal.row_sel } else { pal.surface_bg }))
                .border_brush(Brush::Solid(if self.focus_group_idx.is_none() { pal.accent_soft } else { pal.border }))
                .border_thickness(Thickness::uniform(1.0))
                .padding(Thickness::new(10.0, 7.0, 10.0, 7.0))
                .content(TextBlock::new().text("⊞ 全部工程全景（一张表看全部）").foreground(fg_acc.clone()).font_size(13.0))
                .on_click(context.message(AppMsg::FocusTreeBranch(None)))
                .into(),
        ];

        for (idx, (row, ev)) in self.doc.rows.iter().zip(evals.iter()).enumerate() {
            if row.kind != RowKind::Group {
                continue;
            }
            let is_sel = self.focus_group_idx == Some(idx) || self.selected_row_idx == Some(idx);
            let indent = "  ".repeat(row.level as usize);
            let arrow = if row.collapsed { "▶" } else { "▼" };
            let sum_preview = ev.group_totals.iter().next()
                .map(|(u, v)| format!("{v:.2}{u}"))
                .unwrap_or_else(|| "空".into());

            tree_nav_btns.push(
                Button::new()
                    .horizontal_alignment(HorizontalAlignment::Stretch)
                    .horizontal_content_alignment(HorizontalAlignment::Stretch)
                    .corner_radius(CornerRadius::uniform(7.0))
                    .background(Brush::Solid(if is_sel { pal.row_sel } else { pal.surface_bg }))
                    .border_brush(Brush::Solid(if is_sel { pal.accent_soft } else { pal.border }))
                    .border_thickness(Thickness::uniform(1.0))
                    .padding(Thickness::new(8.0, 6.0, 8.0, 6.0))
                    .on_click(context.message(AppMsg::FocusTreeBranch(Some(idx))))
                    .content(
                        Grid::new().columns([GridLength::Star(1.0), GridLength::Auto]).column_spacing(4.0).children((
                            TextBlock::new().text(format!("{indent}{arrow} {} {}", ev.tree_code, row.name)).foreground(fg_pri.clone()).font_size(12.5).grid_column(0),
                            TextBlock::new().text(sum_preview).foreground(fg_mut.clone()).font_size(11.5).grid_column(1),
                        )),
                    )
                    .into(),
            );
        }

        let tree_ops_grid = Grid::new()
            .columns([GridLength::Star(1.0), GridLength::Star(1.0)])
            .rows([GridLength::Auto, GridLength::Auto])
            .column_spacing(6.0)
            .row_spacing(6.0)
            .children((
                Button::new().horizontal_alignment(HorizontalAlignment::Stretch).corner_radius(rad).background(Brush::Solid(pal.accent)).content(btn_txt("+ 算量行", white)).on_click(context.message(AppMsg::AddItemRow)).grid_row(0).grid_column(0),
                Button::new().horizontal_alignment(HorizontalAlignment::Stretch).corner_radius(rad).background(Brush::Solid(pal.btn_bg)).content(btn_txt("+ 分组节点", pal.text_pri)).on_click(context.message(AppMsg::AddGroupRow)).grid_row(0).grid_column(1),
                Button::new().horizontal_alignment(HorizontalAlignment::Stretch).corner_radius(rad).background(Brush::Solid(pal.btn_bg)).content(btn_txt("← 升级", pal.text_pri)).on_click(context.message(AppMsg::PromoteLevel)).grid_row(1).grid_column(0),
                Button::new().horizontal_alignment(HorizontalAlignment::Stretch).corner_radius(rad).background(Brush::Solid(pal.btn_bg)).content(btn_txt("→ 降级", pal.text_pri)).on_click(context.message(AppMsg::DemoteLevel)).grid_row(1).grid_column(1),
            ));

        let sidebar = round_stretch(
            pal.sidebar_bg,
            pal.border,
            Thickness::uniform(12.0),
            10.0,
            Grid::new()
                .rows([GridLength::Auto, GridLength::Auto, GridLength::Star(1.0), GridLength::Auto])
                .row_spacing(10.0)
                .children((
                    StackPanel::new().spacing(4.0).grid_row(0).children((
                        TextBlock::new().text("工程项目名称").foreground(fg_mut.clone()).font_size(12.0),
                        TextBox::new().text(self.doc.project_name.as_str()).on_text_changed(context.callback(msg_project_name)),
                    )),
                    StackPanel::new().spacing(6.0).grid_row(1).children((
                        TextBlock::new().text("树状结构操作").foreground(fg_mut.clone()).font_size(12.0),
                        tree_ops_grid,
                    )),
                    ScrollViewer::new().grid_row(2).content(StackPanel::new().spacing(5.0).children(tree_nav_btns)),
                    Grid::new().columns([GridLength::Star(1.0), GridLength::Star(1.0)]).column_spacing(6.0).grid_row(3).children((
                        Button::new().horizontal_alignment(HorizontalAlignment::Stretch).corner_radius(rad).background(Brush::Solid(pal.btn_bg)).content(btn_txt("全部展开", pal.text_pri)).on_click(context.message(AppMsg::ExpandAllGroups(true))).grid_column(0),
                        Button::new().horizontal_alignment(HorizontalAlignment::Stretch).corner_radius(rad).background(Brush::Solid(pal.btn_bg)).content(btn_txt("全部收起", pal.text_pri)).on_click(context.message(AppMsg::ExpandAllGroups(false))).grid_column(1),
                    )),
                )),
        )
        .grid_column(0);

        // 3. 中央：树状全景对量一张大表
        let center_workspace: Grid = match self.tab {
            WorkspaceTab::TreeTable => {
                let focus_range = if self.focus_only {
                    self.focus_group_idx.map(|g| self.branch_range(g))
                } else {
                    None
                };

                let scope_label = match (self.focus_group_idx, self.focus_only) {
                    (Some(g), true) => format!("当前仅看分支: {}", self.doc.rows.get(g).map(|r| r.name.as_str()).unwrap_or("")),
                    _ => "当前视图: 全部工程全景一张表（对量汇总一目了然）".into(),
                };

                let sheet_top = round_card(
                    pal.surface_bg,
                    pal.border,
                    Thickness::new(12.0, 8.0, 12.0, 8.0),
                    10.0,
                    Grid::new()
                        .columns([GridLength::Star(1.0), GridLength::Auto, GridLength::Auto, GridLength::Auto])
                        .column_spacing(8.0)
                        .children((
                            TextBlock::new().text(scope_label).foreground(fg_acc.clone()).vertical_alignment(VerticalAlignment::Center).grid_column(0),
                            Button::new().corner_radius(rad).background(Brush::Solid(pal.btn_bg)).content(btn_txt(if self.focus_only { "显示全部全景" } else { "仅看选中分支" }, pal.text_pri)).on_click(context.message(AppMsg::ToggleFocusOnly)).grid_column(1),
                            Button::new().corner_radius(rad).background(Brush::Solid(pal.accent)).content(btn_txt("+ 新增算量行", white)).on_click(context.message(AppMsg::AddItemRow)).grid_column(2),
                            Button::new().corner_radius(rad).background(Brush::Solid(pal.btn_bg)).content(btn_txt("？算式说明", pal.text_pri)).on_click(context.message(AppMsg::ToggleHelpTip)).grid_column(3),
                        )),
                )
                .grid_row(0);

                let help_banner = if self.show_help {
                    round_card(
                        pal.grp1_bg,
                        pal.accent_soft,
                        Thickness::new(12.0, 8.0, 12.0, 8.0),
                        8.0,
                        TextBlock::new()
                            .text("树状对量操作：点击任意行选中后在底部直接改名/改算式即实时重算；分组行自动合计下属工程量；算式支持 [注释]、5%百分号、SIND(角度)、PRISMOID(...)、PIPE_INSU(...)、REBAR_W(d)、跨专业引用 R1 或变量名。")
                            .foreground(fg_pri.clone()),
                    )
                } else {
                    Grid::new()
                }
                .grid_row(1);

                let list_header = round_card(
                    pal.grp1_bg,
                    pal.border,
                    Thickness::new(12.0, 8.0, 12.0, 8.0),
                    8.0,
                    Grid::new()
                        .columns([
                            GridLength::Pixel(64.0), GridLength::Pixel(70.0), GridLength::Pixel(68.0),
                            GridLength::Pixel(210.0), GridLength::Star(1.0), GridLength::Pixel(90.0), GridLength::Pixel(165.0),
                        ])
                        .children((
                            TextBlock::new().text("级/行号").foreground(fg_acc.clone()).grid_column(0),
                            TextBlock::new().text("专业").foreground(fg_acc.clone()).grid_column(1),
                            TextBlock::new().text("变量").foreground(fg_acc.clone()).grid_column(2),
                            TextBlock::new().text("树状分部 / 构件名称").foreground(fg_acc.clone()).grid_column(3),
                            TextBlock::new().text("计算式（整行点击即可选中修改）").foreground(fg_acc.clone()).grid_column(4),
                            TextBlock::new().text("数量/系数").foreground(fg_acc.clone()).grid_column(5),
                            TextBlock::new().text("小计 / 分部汇总").foreground(fg_acc.clone()).grid_column(6),
                        )),
                )
                .grid_row(2);

                let mut row_views: Vec<View> = Vec::new();
                for (idx, (row, ev)) in self.doc.rows.iter().zip(evals.iter()).enumerate() {
                    if !ev.visible {
                        continue;
                    }
                    if let Some(ref rng) = focus_range {
                        if !rng.contains(&idx) {
                            continue;
                        }
                    }

                    let is_sel = self.selected_row_idx == Some(idx);
                    let indent = "   ".repeat(row.level as usize);

                    if row.kind == RowKind::Group {
                        let bg = if is_sel {
                            pal.row_sel
                        } else {
                            match row.level { 0 => pal.grp0_bg, 1 => pal.grp1_bg, _ => pal.grp2_bg }
                        };
                        let bd = if is_sel { pal.accent_soft } else { pal.border };
                        let arrow = if row.collapsed { "▶" } else { "▼" };
                        let sum_text = if ev.group_totals.is_empty() {
                            "—".into()
                        } else {
                            ev.group_totals.iter().map(|(u, v)| format!("{v:.3}{u}")).collect::<Vec<_>>().join(" | ")
                        };

                        let row_bar = Grid::new()
                            .columns([GridLength::Auto, GridLength::Star(1.0)])
                            .column_spacing(6.0)
                            .children((
                                Button::new()
                                    .corner_radius(CornerRadius::uniform(5.0))
                                    .background(Brush::Solid(pal.surface_bg))
                                    .content(btn_txt(arrow, pal.text_acc))
                                    .on_click(context.message(AppMsg::ToggleGroupCollapse(idx)))
                                    .grid_column(0),
                                Button::new()
                                    .horizontal_alignment(HorizontalAlignment::Stretch)
                                    .horizontal_content_alignment(HorizontalAlignment::Stretch)
                                    .corner_radius(CornerRadius::uniform(7.0))
                                    .background(Brush::Solid(bg))
                                    .border_brush(Brush::Solid(bd))
                                    .border_thickness(Thickness::uniform(1.0))
                                    .padding(Thickness::new(10.0, 8.0, 10.0, 8.0))
                                    .on_click(context.message(AppMsg::SelectRow(idx)))
                                    .grid_column(1)
                                    .content(
                                        Grid::new()
                                            .columns([GridLength::Pixel(56.0), GridLength::Pixel(66.0), GridLength::Star(1.0), GridLength::Auto])
                                            .children((
                                                TextBlock::new().text(ev.tree_code.as_str()).foreground(fg_acc.clone()).grid_column(0),
                                                TextBlock::new().text(row.specialty.label()).foreground(fg_mut.clone()).grid_column(1),
                                                TextBlock::new().text(format!("{indent}{}", row.name)).foreground(fg_pri.clone()).font_size(14.0).grid_column(2),
                                                TextBlock::new().text(format!("分部汇总: {sum_text}")).foreground(fg_acc.clone()).grid_column(3),
                                            )),
                                    ),
                            ));
                        row_views.push(row_bar.into());
                    } else {
                        let bg = if is_sel { pal.row_sel } else if idx % 2 == 0 { pal.row_even } else { pal.row_odd };
                        let bd = if is_sel { pal.accent_soft } else { pal.border };
                        let sub_str = match &ev.subtotal {
                            Ok(v) => format!("{v:.3} {}", row.unit),
                            Err(_) => "公式有误".into(),
                        };

                        row_views.push(
                            Button::new()
                                .horizontal_alignment(HorizontalAlignment::Stretch)
                                .horizontal_content_alignment(HorizontalAlignment::Stretch)
                                .corner_radius(CornerRadius::uniform(7.0))
                                .background(Brush::Solid(bg))
                                .border_brush(Brush::Solid(bd))
                                .border_thickness(Thickness::uniform(1.0))
                                .padding(Thickness::new(12.0, 8.0, 12.0, 8.0))
                                .on_click(context.message(AppMsg::SelectRow(idx)))
                                .content(
                                    Grid::new()
                                        .columns([
                                            GridLength::Pixel(64.0), GridLength::Pixel(70.0), GridLength::Pixel(68.0),
                                            GridLength::Pixel(210.0), GridLength::Star(1.0), GridLength::Pixel(90.0), GridLength::Pixel(165.0),
                                        ])
                                        .children((
                                            TextBlock::new().text(ev.seq_label.as_str()).foreground(if is_sel { fg_acc.clone() } else { fg_mut.clone() }).grid_column(0),
                                            TextBlock::new().text(row.specialty.label()).foreground(fg_mut.clone()).grid_column(1),
                                            TextBlock::new().text(row.var_name.as_str()).foreground(fg_acc.clone()).grid_column(2),
                                            TextBlock::new().text(format!("{indent}{}", row.name)).foreground(fg_pri.clone()).grid_column(3),
                                            TextBlock::new().text(row.formula.as_str()).foreground(fg_pri.clone()).grid_column(4),
                                            TextBlock::new().text(row.count_expr.as_str()).foreground(fg_mut.clone()).grid_column(5),
                                            TextBlock::new().text(sub_str).foreground(fg_acc.clone()).grid_column(6),
                                        )),
                                )
                                .into(),
                        );
                    }
                }

                let table_scroll = round_stretch(
                    pal.surface_bg,
                    pal.border,
                    Thickness::uniform(6.0),
                    10.0,
                    Grid::new().children((ScrollViewer::new().content(StackPanel::new().spacing(4.0).children(row_views)),)),
                )
                .grid_row(3);

                let edit_row1 = Grid::new()
                    .columns([GridLength::Auto, GridLength::Star(2.0), GridLength::Auto, GridLength::Pixel(90.0), GridLength::Auto, GridLength::Pixel(110.0), GridLength::Auto, GridLength::Pixel(64.0)])
                    .column_spacing(6.0)
                    .children((
                        TextBlock::new().text("名称:").foreground(fg_mut.clone()).vertical_alignment(VerticalAlignment::Center).grid_column(0),
                        TextBox::new().placeholder_text("输入分部名称或构件项目名称").text(self.draft.name.as_str()).on_text_changed(context.callback(msg_edit_name)).grid_column(1),
                        TextBlock::new().text("变量:").foreground(fg_mut.clone()).vertical_alignment(VerticalAlignment::Center).grid_column(2),
                        TextBox::new().placeholder_text("如 S1").text(self.draft.var_name.as_str()).on_text_changed(context.callback(msg_edit_var_name)).grid_column(3),
                        TextBlock::new().text("数量:").foreground(fg_mut.clone()).vertical_alignment(VerticalAlignment::Center).grid_column(4),
                        TextBox::new().placeholder_text("1").text(self.draft.count_expr.as_str()).on_text_changed(context.callback(msg_edit_count)).grid_column(5),
                        TextBlock::new().text("单位:").foreground(fg_mut.clone()).vertical_alignment(VerticalAlignment::Center).grid_column(6),
                        TextBox::new().placeholder_text("m³").text(self.draft.unit.as_str()).on_text_changed(context.callback(msg_edit_unit)).grid_column(7),
                    ));

                let unit_quick = StackPanel::new().orientation(Orientation::Horizontal).spacing(4.0).children((
                    Button::new().corner_radius(rad).background(Brush::Solid(pal.btn_bg)).content(btn_txt("m²", pal.text_pri)).on_click(context.message(AppMsg::SetEditUnitQuick("m²"))),
                    Button::new().corner_radius(rad).background(Brush::Solid(pal.btn_bg)).content(btn_txt("m³", pal.text_pri)).on_click(context.message(AppMsg::SetEditUnitQuick("m³"))),
                    Button::new().corner_radius(rad).background(Brush::Solid(pal.btn_bg)).content(btn_txt("m", pal.text_pri)).on_click(context.message(AppMsg::SetEditUnitQuick("m"))),
                    Button::new().corner_radius(rad).background(Brush::Solid(pal.btn_bg)).content(btn_txt("kg", pal.text_pri)).on_click(context.message(AppMsg::SetEditUnitQuick("kg"))),
                    Button::new().corner_radius(rad).background(Brush::Solid(pal.btn_bg)).content(btn_txt("t", pal.text_pri)).on_click(context.message(AppMsg::SetEditUnitQuick("t"))),
                    Button::new().corner_radius(rad).background(Brush::Solid(pal.btn_bg)).content(btn_txt("个", pal.text_pri)).on_click(context.message(AppMsg::SetEditUnitQuick("个"))),
                ));

                let edit_row2 = Grid::new().columns([GridLength::Auto, GridLength::Star(1.0), GridLength::Auto]).column_spacing(6.0).children((
                    TextBlock::new().text("算式:").foreground(fg_mut.clone()).vertical_alignment(VerticalAlignment::Center).grid_column(0),
                    TextBox::new().placeholder_text("输入长*宽*高等计算式（支持 [中文注释]），修改即实时重算").text(self.draft.formula.as_str()).on_text_changed(context.callback(msg_edit_formula)).grid_column(1),
                    unit_quick.grid_column(2),
                ));

                let edit_row3 = Grid::new().columns([GridLength::Auto, GridLength::Star(1.0), GridLength::Auto]).column_spacing(6.0).children((
                    TextBlock::new().text("备注:").foreground(fg_mut.clone()).vertical_alignment(VerticalAlignment::Center).grid_column(0),
                    TextBox::new().placeholder_text("图集依据 / 审计备注").text(self.draft.note.as_str()).on_text_changed(context.callback(msg_edit_note)).grid_column(1),
                    StackPanel::new().orientation(Orientation::Horizontal).spacing(5.0).grid_column(2).children((
                        Button::new().corner_radius(rad).background(Brush::Solid(pal.accent)).content(btn_txt("+ 算量行", white)).on_click(context.message(AppMsg::AddItemRow)),
                        Button::new().corner_radius(rad).background(Brush::Solid(pal.btn_bg)).content(btn_txt("复制", pal.text_pri)).on_click(context.message(AppMsg::DuplicateSelectedRow)),
                        Button::new().corner_radius(rad).background(Brush::Solid(pal.btn_bg)).content(btn_txt("←升级", pal.text_pri)).on_click(context.message(AppMsg::PromoteLevel)),
                        Button::new().corner_radius(rad).background(Brush::Solid(pal.btn_bg)).content(btn_txt("→降级", pal.text_pri)).on_click(context.message(AppMsg::DemoteLevel)),
                        Button::new().corner_radius(rad).background(Brush::Solid(pal.btn_bg)).content(btn_txt("↑", pal.text_pri)).on_click(context.message(AppMsg::MoveRowUp)),
                        Button::new().corner_radius(rad).background(Brush::Solid(pal.btn_bg)).content(btn_txt("↓", pal.text_pri)).on_click(context.message(AppMsg::MoveRowDown)),
                        Button::new().corner_radius(rad).background(Brush::Solid(pal.btn_bg)).content(btn_txt("删除", pal.text_pri)).on_click(context.message(AppMsg::DeleteSelectedRow)),
                    )),
                ));

                let edit_card = round_card(
                    pal.surface_bg,
                    pal.border,
                    Thickness::new(12.0, 10.0, 12.0, 10.0),
                    10.0,
                    StackPanel::new().spacing(7.0).children((
                        edit_row1, edit_row2, edit_row3,
                        TextBlock::new().text(self.preview_draft()).foreground(fg_acc.clone()),
                    )),
                )
                .grid_row(4);

                Grid::new()
                    .rows([GridLength::Auto, GridLength::Auto, GridLength::Auto, GridLength::Star(1.0), GridLength::Auto])
                    .row_spacing(6.0)
                    .children((sheet_top, help_banner, list_header, table_scroll, edit_card))
            }

            WorkspaceTab::Cad => {
                if let Some(ref cad) = self.cad_doc {
                    let scale = self.cad_scale_len();
                    let cad_toolbar = round_card(
                        pal.surface_bg,
                        pal.border,
                        Thickness::new(10.0, 8.0, 10.0, 8.0),
                        10.0,
                        StackPanel::new().orientation(Orientation::Horizontal).spacing(6.0).children((
                            Button::new().corner_radius(rad).background(Brush::Solid(pal.btn_bg)).content(btn_txt("放大+", pal.text_pri)).on_click(context.message(AppMsg::CadZoom(1.35))),
                            Button::new().corner_radius(rad).background(Brush::Solid(pal.btn_bg)).content(btn_txt("缩小-", pal.text_pri)).on_click(context.message(AppMsg::CadZoom(0.74))),
                            Button::new().corner_radius(rad).background(Brush::Solid(pal.btn_bg)).content(btn_txt("全图", pal.text_pri)).on_click(context.message(AppMsg::CadResetView)),
                            Button::new().corner_radius(rad).background(Brush::Solid(pal.btn_bg)).content(btn_txt("←", pal.text_pri)).on_click(context.message(AppMsg::CadPan(-0.18, 0.0))),
                            Button::new().corner_radius(rad).background(Brush::Solid(pal.btn_bg)).content(btn_txt("→", pal.text_pri)).on_click(context.message(AppMsg::CadPan(0.18, 0.0))),
                            Button::new().corner_radius(rad).background(Brush::Solid(pal.btn_bg)).content(btn_txt("↑", pal.text_pri)).on_click(context.message(AppMsg::CadPan(0.0, 0.18))),
                            Button::new().corner_radius(rad).background(Brush::Solid(pal.btn_bg)).content(btn_txt("↓", pal.text_pri)).on_click(context.message(AppMsg::CadPan(0.0, -0.18))),
                            Button::new().corner_radius(rad).background(Brush::Solid(if self.cad_mm_to_m { pal.accent } else { pal.btn_bg })).content(btn_txt("mm→m", if self.cad_mm_to_m { white } else { pal.text_pri })).on_click(context.message(AppMsg::SetCadUnitMmToM(true))),
                            Button::new().corner_radius(rad).background(Brush::Solid(if !self.cad_mm_to_m { pal.accent } else { pal.btn_bg })).content(btn_txt("原值 m", if !self.cad_mm_to_m { white } else { pal.text_pri })).on_click(context.message(AppMsg::SetCadUnitMmToM(false))),
                        )),
                    ).grid_row(0);

                    let preview_view: View = if let Some(ref png) = self.cad_preview_path {
                        let uri = format!("file:///{}", png.to_string_lossy().replace('\\', "/"));
                        match Image::new().source(uri.as_str()) {
                            Ok(img) => img.into(),
                            Err(_) => TextBlock::new().text("预览图加载失败").foreground(fg_mut.clone()).into(),
                        }
                    } else {
                        TextBlock::new().text("正在渲染图纸...").foreground(fg_mut.clone()).into()
                    };

                    let canvas_box = round_stretch(
                        Color::argb(255, 24, 28, 36),
                        pal.border,
                        Thickness::uniform(6.0),
                        10.0,
                        Grid::new().children((preview_view,)),
                    ).grid_column(0);

                    let mut extract_items: Vec<View> = Vec::new();
                    for (lname, stat) in &cad.layers {
                        let len_m = stat.total_length_raw * scale;
                        let vis_txt = if stat.visible { "显" } else { "隐" };
                        let mut layer_children: Vec<View> = vec![
                            Grid::new().columns([GridLength::Auto, GridLength::Star(1.0), GridLength::Auto]).column_spacing(6.0).children((
                                Button::new().corner_radius(rad).background(Brush::Solid(pal.btn_bg)).content(btn_txt(vis_txt, pal.text_pri)).on_click(context.message(AppMsg::ToggleCadLayer(lname.clone()))).grid_column(0),
                                TextBlock::new().text(format!("[{lname}] ({}图元) 总长 {len_m:.2}m", stat.entity_count)).foreground(fg_pri.clone()).grid_column(1),
                                Button::new().corner_radius(rad).background(Brush::Solid(pal.accent)).content(btn_txt("+入大表(长)", white)).on_click(context.message(AppMsg::ImportCadLayerLength(lname.clone()))).grid_column(2),
                            )).into(),
                        ];
                        for (ri, reg) in stat.closed_regions.iter().take(10).enumerate() {
                            let area_m2 = reg.area_raw * scale * scale;
                            let peri_m = reg.perimeter_raw * scale;
                            layer_children.push(
                                StackPanel::new().orientation(Orientation::Horizontal).spacing(4.0).children((
                                    TextBlock::new().text(format!("  闭合#{}: {area_m2:.2}m² (周{peri_m:.2}m)", ri + 1)).foreground(fg_acc.clone()),
                                    Button::new().corner_radius(rad).background(Brush::Solid(pal.btn_bg)).content(btn_txt("+面积", pal.text_pri)).on_click(context.message(AppMsg::ImportCadClosedRegion(lname.clone(), ri, false))),
                                    Button::new().corner_radius(rad).background(Brush::Solid(pal.btn_bg)).content(btn_txt("+装修3件套", pal.text_pri)).on_click(context.message(AppMsg::ImportCadClosedRegion(lname.clone(), ri, true))),
                                )).into(),
                            );
                        }
                        for (bname, &bcnt) in &stat.block_counts {
                            layer_children.push(
                                StackPanel::new().orientation(Orientation::Horizontal).spacing(6.0).children((
                                    TextBlock::new().text(format!("  图块 [{bname}] × {bcnt} 个")).foreground(fg_mut.clone()),
                                    Button::new().corner_radius(rad).background(Brush::Solid(pal.btn_bg)).content(btn_txt("+入大表(个)", pal.text_pri)).on_click(context.message(AppMsg::ImportCadBlockCount(lname.clone(), bname.clone()))),
                                )).into(),
                            );
                        }
                        extract_items.push(round_card(pal.subtle_bg, pal.border, Thickness::uniform(8.0), 8.0, StackPanel::new().spacing(4.0).children(layer_children)).into());
                    }

                    let extract_panel = round_stretch(
                        pal.surface_bg,
                        pal.border,
                        Thickness::uniform(8.0),
                        10.0,
                        Grid::new().children((ScrollViewer::new().content(StackPanel::new().spacing(6.0).children(extract_items)),)),
                    ).grid_column(1);

                    Grid::new().rows([GridLength::Auto, GridLength::Star(1.0)]).row_spacing(6.0).children((
                        cad_toolbar,
                        Grid::new().columns([GridLength::Star(1.3), GridLength::Star(1.0)]).column_spacing(8.0).grid_row(1).children((canvas_box, extract_panel)),
                    ))
                } else {
                    round_card(
                        pal.surface_bg,
                        pal.border,
                        Thickness::uniform(32.0),
                        10.0,
                        StackPanel::new().spacing(12.0).children((
                            TextBlock::new().text("CAD DWG / DXF 图纸取量工作台").foreground(fg_pri.clone()).font_size(18.0),
                            TextBlock::new()
                                .text("点击下方按钮导入 .dxf 或 AutoCAD/天正 .dwg 图纸。\n提取的线段长度、闭合面积和图块数量会直接插入到你当前树状算量表的对应节点下。")
                                .foreground(fg_mut.clone()),
                            Button::new().corner_radius(rad).background(Brush::Solid(pal.accent)).content(btn_txt("选择并导入 DWG / DXF 图纸", white)).on_click(context.message(AppMsg::PickImportCad)),
                        )),
                    )
                }
            }
        }.grid_column(1);

        // 4. 右侧：参数化公式向导
        let wizard_panel: View = if self.settings.show_wizard {
            let kinds = WizardKind::all();
            let tpl_grid = Grid::new()
                .columns([GridLength::Star(1.0), GridLength::Star(1.0)])
                .rows([GridLength::Auto, GridLength::Auto, GridLength::Auto])
                .column_spacing(6.0)
                .row_spacing(6.0)
                .children((
                    Button::new().horizontal_alignment(HorizontalAlignment::Stretch).corner_radius(rad).background(Brush::Solid(if self.wizard_kind == kinds[0] { pal.accent } else { pal.btn_bg })).content(btn_txt(kinds[0].title(), if self.wizard_kind == kinds[0] { white } else { pal.text_pri })).on_click(context.message(AppMsg::SelectWizard(kinds[0]))).grid_row(0).grid_column(0),
                    Button::new().horizontal_alignment(HorizontalAlignment::Stretch).corner_radius(rad).background(Brush::Solid(if self.wizard_kind == kinds[1] { pal.accent } else { pal.btn_bg })).content(btn_txt(kinds[1].title(), if self.wizard_kind == kinds[1] { white } else { pal.text_pri })).on_click(context.message(AppMsg::SelectWizard(kinds[1]))).grid_row(0).grid_column(1),
                    Button::new().horizontal_alignment(HorizontalAlignment::Stretch).corner_radius(rad).background(Brush::Solid(if self.wizard_kind == kinds[2] { pal.accent } else { pal.btn_bg })).content(btn_txt(kinds[2].title(), if self.wizard_kind == kinds[2] { white } else { pal.text_pri })).on_click(context.message(AppMsg::SelectWizard(kinds[2]))).grid_row(1).grid_column(0),
                    Button::new().horizontal_alignment(HorizontalAlignment::Stretch).corner_radius(rad).background(Brush::Solid(if self.wizard_kind == kinds[3] { pal.accent } else { pal.btn_bg })).content(btn_txt(kinds[3].title(), if self.wizard_kind == kinds[3] { white } else { pal.text_pri })).on_click(context.message(AppMsg::SelectWizard(kinds[3]))).grid_row(1).grid_column(1),
                    Button::new().horizontal_alignment(HorizontalAlignment::Stretch).corner_radius(rad).background(Brush::Solid(if self.wizard_kind == kinds[4] { pal.accent } else { pal.btn_bg })).content(btn_txt(kinds[4].title(), if self.wizard_kind == kinds[4] { white } else { pal.text_pri })).on_click(context.message(AppMsg::SelectWizard(kinds[4]))).grid_row(2).grid_column(0),
                    Button::new().horizontal_alignment(HorizontalAlignment::Stretch).corner_radius(rad).background(Brush::Solid(if self.wizard_kind == kinds[5] { pal.accent } else { pal.btn_bg })).content(btn_txt(kinds[5].title(), if self.wizard_kind == kinds[5] { white } else { pal.text_pri })).on_click(context.message(AppMsg::SelectWizard(kinds[5]))).grid_row(2).grid_column(1),
                ));

            let fields = self.wizard_kind.fields();
            let (_, target_lvl, _) = self.target_insert_pos_and_level();
            let preview_rows = self.wizard_kind.build_rows(target_lvl, &self.wizard_vals);
            let preview_str = preview_rows.first().map(|r| format!("将生成算式:\n{}", r.formula)).unwrap_or_default();

            round_stretch(
                pal.surface_bg,
                pal.border,
                Thickness::uniform(12.0),
                10.0,
                Grid::new()
                    .rows([GridLength::Auto, GridLength::Auto, GridLength::Star(1.0), GridLength::Auto])
                    .row_spacing(10.0)
                    .children((
                        StackPanel::new().spacing(6.0).grid_row(0).children((
                            TextBlock::new().text("参数化公式向导（像兔兔一样填数字）").foreground(fg_pri.clone()).font_size(14.0),
                            tpl_grid,
                        )),
                        StackPanel::new().spacing(6.0).grid_row(1).children((
                            TextBlock::new().text(fields[0].0).foreground(fg_mut.clone()).font_size(12.0),
                            TextBox::new().text(self.wizard_vals[0].as_str()).on_text_changed(context.callback(msg_wiz0)),
                            TextBlock::new().text(fields[1].0).foreground(fg_mut.clone()).font_size(12.0),
                            TextBox::new().text(self.wizard_vals[1].as_str()).on_text_changed(context.callback(msg_wiz1)),
                            TextBlock::new().text(fields[2].0).foreground(fg_mut.clone()).font_size(12.0),
                            TextBox::new().text(self.wizard_vals[2].as_str()).on_text_changed(context.callback(msg_wiz2)),
                            TextBlock::new().text(fields[3].0).foreground(fg_mut.clone()).font_size(12.0),
                            TextBox::new().text(self.wizard_vals[3].as_str()).on_text_changed(context.callback(msg_wiz3)),
                            TextBlock::new().text(fields[4].0).foreground(fg_mut.clone()).font_size(12.0),
                            TextBox::new().text(self.wizard_vals[4].as_str()).on_text_changed(context.callback(msg_wiz4)),
                        )),
                        ScrollViewer::new().grid_row(2).content(
                            TextBlock::new().text(preview_str).foreground(fg_acc.clone()).font_size(12.0),
                        ),
                        Button::new()
                            .horizontal_alignment(HorizontalAlignment::Stretch)
                            .corner_radius(rad)
                            .background(Brush::Solid(pal.accent))
                            .padding(Thickness::new(10.0, 9.0, 10.0, 9.0))
                            .content(btn_txt("计算并加入树状大表", white))
                            .on_click(context.message(AppMsg::ApplyWizardToTree))
                            .grid_row(3),
                    )),
            )
            .grid_column(2)
            .into()
        } else {
            Grid::new().grid_column(2).into()
        };

        // 5. 全工程汇总状态栏
        let mut unit_totals: BTreeMap<String, f64> = BTreeMap::new();
        for (row, ev) in self.doc.rows.iter().zip(evals.iter()) {
            if row.kind == RowKind::Item {
                if let Ok(val) = ev.subtotal {
                    let u = if row.unit.trim().is_empty() { "无单位".into() } else { row.unit.trim().to_string() };
                    *unit_totals.entry(u).or_insert(0.0) += val;
                }
            }
        }
        let summary_str = if unit_totals.is_empty() {
            "暂无计算项".into()
        } else {
            unit_totals.iter().map(|(u, v)| format!("{u}: {v:.3}")).collect::<Vec<_>>().join("  |  ")
        };

        let status_bar = round_card(
            pal.surface_bg,
            pal.border,
            Thickness::new(12.0, 6.0, 12.0, 6.0),
            8.0,
            TextBlock::new()
                .text(format!("全工程总汇总 -> {}   |   {}", summary_str, self.status_text))
                .foreground(fg_mut),
        ).grid_row(3);

        let mid_cols = if self.settings.show_wizard {
            [GridLength::Pixel(245.0), GridLength::Star(1.0), GridLength::Pixel(295.0)]
        } else {
            [GridLength::Pixel(245.0), GridLength::Star(1.0), GridLength::Pixel(0.0)]
        };

        let root_grid = Grid::new()
            .rows([GridLength::Auto, GridLength::Auto, GridLength::Star(1.0), GridLength::Auto])
            .row_spacing(8.0)
            .margin(Thickness::new(10.0, 8.0, 10.0, 8.0))
            .children((
                top_bar,
                settings_bar,
                Grid::new().columns(mid_cols).column_spacing(8.0).grid_row(2).children((sidebar, center_workspace, wizard_panel)),
                status_bar,
            ));

        let outer = Grid::new().children((
            Border::new().background(Brush::Solid(pal.canvas_bg)),
            root_grid,
        ));

        context.window_frame("工程算盘 v0.4 - 树状全景计算书 & CAD取量", outer)
    }
}

fn main() {
    App::run_component::<GcspApp>(()).unwrap();
}
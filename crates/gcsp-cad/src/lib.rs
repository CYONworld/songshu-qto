use dxf::entities::EntityType;
use dxf::Drawing;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum CadPrimitive {
    Line { layer: String, x1: f64, y1: f64, x2: f64, y2: f64, color_idx: i16 },
    Polyline {
        layer: String, pts: Vec<(f64, f64)>, closed: bool, color_idx: i16,
        /// DXF 凸度：bulges[i] 作用于 pts[i] -> pts[i+1]（闭合时末点 -> 首点）。
        /// tan(圆心角/4)，正值逆时针；0 为直线。旧工程文件无此字段。
        #[serde(default)]
        bulges: Vec<f64>,
    },
    Circle { layer: String, cx: f64, cy: f64, r: f64, color_idx: i16 },
    Arc { layer: String, cx: f64, cy: f64, r: f64, start_deg: f64, end_deg: f64, color_idx: i16 },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClosedRegionItem {
    pub layer: String,
    pub area_raw: f64,
    pub perimeter_raw: f64,
    /// 闭合环中心（图纸坐标），画布编号徽章与点击拾取用；旧工程文件无此字段时为 (0,0)，恢复时回填
    #[serde(default)]
    pub center: (f64, f64),
    /// 闭合环范围 (min_x, min_y, max_x, max_y)，定位缩放用
    #[serde(default)]
    pub bounds: (f64, f64, f64, f64),
}

impl ClosedRegionItem {
    pub fn new(layer: String, area_raw: f64, perimeter_raw: f64, center: (f64, f64), bounds: (f64, f64, f64, f64)) -> Self {
        Self { layer, area_raw, perimeter_raw, center, bounds }
    }
    pub fn has_geometry(&self) -> bool {
        (self.bounds.2 - self.bounds.0).abs() > 1e-9 || (self.bounds.3 - self.bounds.1).abs() > 1e-9
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum LayerSemantic {
    #[default]
    Quantifiable,     // 可计量几何/图块
    NonQuantifiable,  // 文字/标注/尺寸/辅助线（默认不参与算量）
}

/// 构件类别：按图层名关键词识别墙/柱/梁/门窗/轴线/标注，
/// 画布按类别着色、筛选，右侧列表按类别分组，闭合环标注类别。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ComponentCategory {
    Wall,       // 墙体
    Column,     // 柱子
    Beam,       // 梁
    DoorWindow, // 门窗
    Axis,       // 轴线/轴网
    Annotation, // 标注/文字/尺寸
    Other,      // 其他
}

impl ComponentCategory {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Wall => "墙体", Self::Column => "柱子", Self::Beam => "梁",
            Self::DoorWindow => "门窗", Self::Axis => "轴线",
            Self::Annotation => "标注", Self::Other => "其他",
        }
    }
    /// 画布着色 (r,g,b)：墙橙红、柱品红最醒目，轴线/标注压暗
    pub fn color_rgb(&self) -> (u8, u8, u8) {
        match self {
            Self::Wall => (255, 122, 26),
            Self::Column => (255, 45, 149),
            Self::Beam => (56, 189, 248),
            Self::DoorWindow => (74, 222, 128),
            Self::Axis => (100, 116, 139),
            Self::Annotation => (120, 130, 145),
            Self::Other => (203, 213, 225),
        }
    }
    pub fn all() -> [Self; 7] {
        [Self::Wall, Self::Column, Self::Beam, Self::DoorWindow, Self::Axis, Self::Annotation, Self::Other]
    }
}

/// 按图层名识别构件类别。顺序：轴线/标注优先（避免「墙标注」误判为墙），
/// 再门窗、柱、梁、墙。中文用包含匹配；英文长词包含匹配；
/// 短代码（KZ/GZ/MC/KL 等）按分词前缀匹配，避免误伤（如 "SKETCH" 含 K...）。
pub fn classify_layer_category(layer_name: &str) -> ComponentCategory {
    let up = layer_name.to_ascii_uppercase();
    let has_cn = |keys: &[&str]| keys.iter().any(|k| layer_name.contains(k));
    let has_word = |keys: &[&str]| keys.iter().any(|k| up.contains(k));
    // 分词：按非字母数字切分，短代码匹配 token 本身或 token 以代码+数字开头（如 KZ1、MC-2）
    let tokens: Vec<&str> = up.split(|c: char| !c.is_ascii_alphanumeric()).filter(|t| !t.is_empty()).collect();
    let has_code = |codes: &[&str]| tokens.iter().any(|t| codes.iter().any(|c| {
        *t == *c || (t.starts_with(c) && t[c.len()..].chars().next().map(|ch| ch.is_ascii_digit()).unwrap_or(false))
    }));

    if has_cn(&["轴线", "轴网", "轴号"]) || has_word(&["AXIS", "GRID"]) || has_code(&["AX", "ZW"]) {
        return ComponentCategory::Axis;
    }
    if has_cn(&["标注", "文字", "尺寸", "说明", "图框", "填充", "引注", "标高"])
        || has_word(&["DIM", "TEXT", "NOTE", "ANNO", "TITLE", "FRAME", "HATCH", "DEFPOINTS", "LEADER"])
        || has_code(&["TXT", "BZ"]) {
        return ComponentCategory::Annotation;
    }
    if has_cn(&["门窗", "门", "窗"]) || has_word(&["DOOR", "WINDOW", "MENCHUANG"]) || has_code(&["MC", "MEN", "CHUANG"]) {
        return ComponentCategory::DoorWindow;
    }
    if has_cn(&["柱"]) || has_word(&["COLUMN", "COLU", "ZHU"]) || has_code(&["KZ", "GZ", "LZ", "XZ", "ZZ", "COL"]) {
        return ComponentCategory::Column;
    }
    if has_cn(&["梁"]) || has_word(&["BEAM", "LIANG"]) || has_code(&["KL", "WKL", "LL", "XL", "GL"]) {
        return ComponentCategory::Beam;
    }
    if has_cn(&["墙"]) || has_word(&["WALL", "QIANG"]) || has_code(&["QT", "JQ", "NQ", "WQ"]) {
        return ComponentCategory::Wall;
    }
    ComponentCategory::Other
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LayerStat {
    pub layer_name: String,
    pub entity_count: usize,
    pub text_count: usize,
    pub total_length_raw: f64,
    pub closed_regions: Vec<ClosedRegionItem>,
    pub block_counts: BTreeMap<String, usize>,
    pub visible: bool,
    #[serde(default)]
    pub semantic: LayerSemantic,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ImportDiagnostics {
    pub geometry_count: usize,
    pub closed_count: usize,
    pub block_count: usize,
    pub text_count: usize,
    pub ignored_layer_count: usize,
    pub unsupported_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CadDocument {
    pub display_name: String,
    pub source_sha256: String,
    pub primitives: Vec<CadPrimitive>,
    pub layers: BTreeMap<String, LayerStat>,
    /// 全图范围（含远处离群图元/图框），保留原始信息
    pub bounds: (f64, f64, f64, f64),
    /// 主体图纸范围（稳健裁剪离群图元后），画布默认显示范围；旧工程文件为 None，恢复时现算
    #[serde(default)]
    pub view_bounds: Option<(f64, f64, f64, f64)>,
    pub raw_entity_count: usize,
    pub diagnostics: ImportDiagnostics,
    pub note: String,
}

impl CadDocument {
    pub fn to_json(&self) -> Result<String, String> {
        serde_json::to_string(self).map_err(|e| format!("序列化图纸失败: {e}"))
    }
    pub fn from_json(s: &str) -> Result<Self, String> {
        let mut doc: Self = serde_json::from_str(s).map_err(|e| format!("恢复图纸失败: {e}"))?;
        doc.backfill_geometry();
        Ok(doc)
    }

    /// 旧版 .gcsp 里闭合环没有中心/范围、也没有 view_bounds：从图元现算回填，
    /// 这样老工程打开后编号徽章、点击拾取、定位缩放同样可用。
    pub fn backfill_geometry(&mut self) {
        if self.view_bounds.is_none() {
            self.view_bounds = Some(robust_view_bounds(&self.primitives, self.bounds));
        }
        // 按图层收集闭合图元几何（顺序与导入时一致）
        let mut geom_by_layer: BTreeMap<String, Vec<((f64, f64), (f64, f64, f64, f64))>> = BTreeMap::new();
        for prim in &self.primitives {
            match prim {
                CadPrimitive::Polyline { layer, pts, closed: true, bulges, .. } if calc_poly_metrics(pts, bulges, true).1 > 1e-6 => {
                    let path = tessellate(pts, bulges, true);
                    geom_by_layer.entry(layer.clone()).or_default().push((polygon_centroid(&path), points_bounds(&path)));
                }
                CadPrimitive::Circle { layer, cx, cy, r, .. } => {
                    geom_by_layer.entry(layer.clone()).or_default()
                        .push(((*cx, *cy), (cx - r, cy - r, cx + r, cy + r)));
                }
                _ => {}
            }
        }
        for (lname, stat) in self.layers.iter_mut() {
            if stat.closed_regions.iter().all(|r| r.has_geometry()) { continue; }
            if let Some(geoms) = geom_by_layer.get(lname) {
                for (reg, (center, bounds)) in stat.closed_regions.iter_mut().zip(geoms.iter()) {
                    if !reg.has_geometry() { reg.center = *center; reg.bounds = *bounds; }
                }
            }
        }
    }

    /// 画布默认显示范围：主体范围（裁掉离群图元），无则退回全图范围
    pub fn effective_view_bounds(&self) -> (f64, f64, f64, f64) {
        match self.view_bounds {
            Some(b) if (b.2 - b.0).abs() > 1e-9 && (b.3 - b.1).abs() > 1e-9 => b,
            _ => robust_view_bounds(&self.primitives, self.bounds),
        }
    }
}

fn classify_layer_semantic(layer_name: &str, text_count: usize, geom_len: f64, block_cnt: usize) -> LayerSemantic {
    let up = layer_name.to_ascii_uppercase();
    let is_noise_name = ["NOTE", "TEXT", "TXT", "DIM", "ANNO", "AXIS", "TITLE", "FRAME", "HATCH", "DEFPOINTS"]
        .iter().any(|k| up.contains(k))
        || ["文字", "标注", "尺寸", "说明", "图框", "轴号", "填充", "辅助"].iter().any(|k| layer_name.contains(k));
    if is_noise_name || (text_count > 0 && geom_len < 1e-4 && block_cnt == 0) {
        LayerSemantic::NonQuantifiable
    } else {
        LayerSemantic::Quantifiable
    }
}

fn compute_file_sha256(path: &Path) -> String {
    match std::fs::read(path) {
        Ok(bytes) => {
            let mut hasher = Sha256::new();
            hasher.update(&bytes);
            format!("{:x}", hasher.finalize())[..16].to_string()
        }
        Err(_) => "unknown".into(),
    }
}

// ---------- v1.2.0: DWG 转换器发现（环境变量 / 注册表 / 多盘扫描）+ 真实失败日志 ----------

fn env_exe(var: &str, exe_names: &[&str], log: &mut Vec<String>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(v) = std::env::var(var) {
        let v = v.trim().trim_matches('"').to_string();
        if !v.is_empty() {
            let p = PathBuf::from(&v);
            if p.is_file() {
                log.push(format!("[环境变量 {var}] 指定文件: {}", p.display()));
                out.push(p);
            } else if p.is_dir() {
                for name in exe_names {
                    let cand = p.join(name);
                    if cand.is_file() {
                        log.push(format!("[环境变量 {var}] 目录中找到: {}", cand.display()));
                        out.push(cand);
                    }
                }
                if out.is_empty() {
                    log.push(format!("[环境变量 {var}] 目录 {} 下未找到 {:?}", p.display(), exe_names));
                }
            } else {
                log.push(format!("[环境变量 {var}] 路径不存在: {v}"));
            }
        }
    }
    out
}

/// 从一段文本（注册表输出等）里提取形似 Windows 路径、且以目标 exe 结尾的片段
fn extract_exe_paths(text: &str, exe_names: &[&str]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    let lower = text.to_ascii_lowercase();
    for name in exe_names {
        let needle = name.to_ascii_lowercase();
        let mut start = 0usize;
        while let Some(pos) = lower[start..].find(&needle) {
            let match_start = start + pos;
            let end = match_start + needle.len();
            // 向前回溯到最近的引号/换行边界（按 char 边界，避免切碎中文）
            let mut begin = 0usize;
            for (i, c) in text[..match_start].char_indices() {
                if c == '"' || c == '\'' || c == '\n' || c == '\r' || c == '\t' {
                    begin = i + c.len_utf8();
                }
            }
            // 若片段里有盘符 X:\，从盘符处开始（去掉注册表键名等前缀）
            let seg = &text[begin..end];
            let seg_bytes = seg.as_bytes();
            let mut drive_at: Option<usize> = None;
            if seg_bytes.len() > 2 {
                for i in 0..seg_bytes.len() - 2 {
                    if seg_bytes[i].is_ascii_alphabetic() && seg_bytes[i + 1] == b':' && seg_bytes[i + 2] == b'\\' {
                        drive_at = Some(i);
                    }
                }
            }
            let cand = match drive_at {
                Some(i) => seg[i..].trim().trim_matches('"').trim().to_string(),
                None => seg.trim().trim_matches('"').trim().to_string(),
            };
            if cand.len() > name.len() {
                let p = PathBuf::from(&cand);
                if !out.contains(&p) { out.push(p); }
            }
            start = end;
        }
    }
    out
}

fn reg_query(key: &str, log: &mut Vec<String>) -> String {
    match Command::new("reg").args(["query", key, "/s"]).output() {
        Ok(out) => {
            let stdout = String::from_utf8_lossy(&out.stdout).to_string();
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            // 注册表键不存在是正常情况（未装对应软件），不逐条记日志，避免刷屏
            let _ = stderr;
            stdout
        }
        Err(e) => {
            log.push(format!("[注册表] 无法执行 reg query {key}: {e}"));
            String::new()
        }
    }
}

/// 注册表搜索 AutoCAD / 天正(Tangent) / ODA 安装路径
fn registry_exe_candidates(exe_names: &[&str], log: &mut Vec<String>) -> Vec<PathBuf> {
    let keys = [
        r"HKLM\SOFTWARE\Autodesk\AutoCAD",
        r"HKCU\SOFTWARE\Autodesk\AutoCAD",
        r"HKLM\SOFTWARE\WOW6432Node\Autodesk\AutoCAD",
        r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\acad.exe",
        r"HKCU\SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\acad.exe",
        r"HKLM\SOFTWARE\Tangent",
        r"HKCU\SOFTWARE\Tangent",
        r"HKLM\SOFTWARE\WOW6432Node\Tangent",
        r"HKLM\SOFTWARE\天正",
        r"HKCU\SOFTWARE\天正",
        r"HKLM\SOFTWARE\ODA",
        r"HKLM\SOFTWARE\Open Design Alliance",
    ];
    let mut out: Vec<PathBuf> = Vec::new();
    for key in keys {
        let text = reg_query(key, log);
        if text.is_empty() { continue; }
        // 1) 直接出现 exe 全路径
        for p in extract_exe_paths(&text, exe_names) {
            if p.is_file() && !out.contains(&p) {
                log.push(format!("[注册表] {key} -> {}", p.display()));
                out.push(p);
            }
        }
        // 2) 安装目录类键值（InstallLocation / AcadLocation / Location 等）：拼 exe 名
        for line in text.lines() {
            let low = line.to_ascii_lowercase();
            if low.contains("installlocation") || low.contains("acadlocation") || low.contains("installpath") || low.contains("location") {
                if let Some(idx) = line.find("REG_SZ") {
                    let dir = line[idx + 6..].trim().trim_matches('"');
                    if dir.len() > 3 {
                        for name in exe_names {
                            let cand = Path::new(dir).join(name);
                            if cand.is_file() && !out.contains(&cand) {
                                log.push(format!("[注册表] {key} 安装目录 -> {}", cand.display()));
                                out.push(cand);
                            }
                        }
                    }
                }
            }
        }
    }
    out
}

fn scan_dir_for_exes(dir: &Path, exe_names: &[&str], depth: usize, out: &mut Vec<PathBuf>) {
    if depth == 0 || out.len() >= 24 { return; }
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            scan_dir_for_exes(&path, exe_names, depth - 1, out);
        } else if let Some(fname) = path.file_name().and_then(|n| n.to_str()) {
            if exe_names.iter().any(|n| n.eq_ignore_ascii_case(fname)) && !out.contains(&path) {
                out.push(path);
            }
        }
        if out.len() >= 24 { return; }
    }
}

/// 扫描 C/D/E 盘常见安装目录
fn disk_scan_candidates(exe_names: &[&str], log: &mut Vec<String>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    let roots = [
        "Program Files\\Autodesk", "Program Files (x86)\\Autodesk", "Autodesk",
        "Program Files\\ODA", "Program Files (x86)\\ODA", "ODA",
        "Program Files\\Tangent", "Program Files (x86)\\Tangent", "Tangent",
        "天正", "Program Files\\天正",
    ];
    for drive in ["C", "D", "E"] {
        for root in roots {
            let dir = PathBuf::from(format!("{drive}:\\{root}"));
            if dir.is_dir() {
                let before = out.len();
                scan_dir_for_exes(&dir, exe_names, 3, &mut out);
                if out.len() > before {
                    log.push(format!("[磁盘扫描] {} 找到 {} 个候选", dir.display(), out.len() - before));
                }
            }
        }
    }
    out
}

fn dedup_existing(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for p in paths {
        if p.is_file() && !out.contains(&p) { out.push(p); }
    }
    out
}

fn find_oda_candidates(log: &mut Vec<String>) -> Vec<PathBuf> {
    let names = ["ODAFileConverter.exe"];
    let mut all = env_exe("GCSP_ODA_PATH", &names, log);
    all.extend(registry_exe_candidates(&names, log));
    all.extend(disk_scan_candidates(&names, log));
    dedup_existing(all)
}

fn find_autocad_candidates(log: &mut Vec<String>) -> (Vec<PathBuf>, Vec<PathBuf>) {
    // 返回 (accoreconsole 候选, acad.exe 候选)
    let mut core = env_exe("GCSP_ACAD_PATH", &["accoreconsole.exe"], log);
    let mut acad = env_exe("GCSP_ACAD_PATH", &["acad.exe"], log);
    core.extend(registry_exe_candidates(&["accoreconsole.exe"], log));
    acad.extend(registry_exe_candidates(&["acad.exe"], log));
    core.extend(disk_scan_candidates(&["accoreconsole.exe"], log));
    acad.extend(disk_scan_candidates(&["acad.exe"], log));
    // acad.exe 同目录通常有 accoreconsole.exe，反之亦然
    for a in acad.clone() {
        if let Some(dir) = a.parent() { core.push(dir.join("accoreconsole.exe")); }
    }
    for c in core.clone() {
        if let Some(dir) = c.parent() { acad.push(dir.join("acad.exe")); }
    }
    (dedup_existing(core), dedup_existing(acad))
}

fn brief_output(out: &std::process::Output) -> String {
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    let mut parts = vec![format!("退出码 {}", out.status)];
    if !stdout.is_empty() { parts.push(format!("stdout: {}", stdout.chars().take(400).collect::<String>())); }
    if !stderr.is_empty() { parts.push(format!("stderr: {}", stderr.chars().take(400).collect::<String>())); }
    parts.join(" | ")
}


/// 内置纯 Rust DWG 转换（acadrust）：无需 AutoCAD/ODA，DWG R12-R2018+ -> DXF。
/// 天正等自定义对象可能只保留代理图形或丢失，失败时由调用方回退外部转换。
fn convert_dwg_builtin(dwg_path: &Path, out_dxf: &Path, log: &mut Vec<String>) -> bool {
    let dwg_owned = dwg_path.to_path_buf();
    let out_owned = out_dxf.to_path_buf();
    // 解析器面对损坏/非标文件可能 panic，捕获后回退外部路径，不拖垮应用
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || -> Result<usize, String> {
        let mut reader = acadrust::DwgReader::from_file(&dwg_owned).map_err(|e| e.to_string())?;
        let doc = reader.read().map_err(|e| e.to_string())?;
        let n = doc.entities().count();
        acadrust::DxfWriter::new(&doc).write_to_file(&out_owned).map_err(|e| e.to_string())?;
        Ok(n)
    }));
    match result {
        Ok(Ok(n)) if out_dxf.exists() => {
            log.push(format!("[内置 acadrust] DWG 解析成功，实体 {n} 个，已写出 DXF"));
            true
        }
        Ok(Ok(_)) => { log.push("[内置 acadrust] 未写出 DXF 文件".into()); false }
        Ok(Err(e)) => { log.push(format!("[内置 acadrust] 转换失败: {e}")); false }
        Err(_) => { log.push("[内置 acadrust] 解析异常(panic)，已回退外部转换".into()); false }
    }
}

pub fn convert_dwg_to_temp_dxf(dwg_path: &Path) -> Result<(PathBuf, String), String> {
    let temp_dir = std::env::temp_dir().join("squirrel_qty_cad");
    std::fs::create_dir_all(&temp_dir).map_err(|e| format!("创建临时目录失败: {e}"))?;
    let stem = dwg_path.file_stem().and_then(|s| s.to_str()).unwrap_or("drawing");
    let out_dxf = temp_dir.join(format!("{stem}_converted.dxf"));
    let _ = std::fs::remove_file(&out_dxf);
    let mut log: Vec<String> = Vec::new();

    // 0) 内置纯 Rust 转换（无 AutoCAD 也能导入 DWG）
    if convert_dwg_builtin(dwg_path, &out_dxf, &mut log) {
        return Ok((out_dxf, "通过内置引擎转换 DWG 成功（无需 AutoCAD）".into()));
    }

    // 1) ODA File Converter
    let oda_cands = find_oda_candidates(&mut log);
    if oda_cands.is_empty() {
        log.push("[ODA] 未找到 ODAFileConverter.exe（可设置环境变量 GCSP_ODA_PATH 指向其 exe 或所在目录）".into());
    }
    for oda_exe in &oda_cands {
        let in_dir = temp_dir.join("oda_in");
        let _ = std::fs::remove_dir_all(&in_dir);
        if let Err(e) = std::fs::create_dir_all(&in_dir) {
            log.push(format!("[ODA] 创建临时输入目录失败: {e}"));
            continue;
        }
        let copy_dwg = in_dir.join(dwg_path.file_name().unwrap_or_default());
        if let Err(e) = std::fs::copy(dwg_path, &copy_dwg) {
            log.push(format!("[ODA] 复制 DWG 到临时目录失败: {e}"));
            continue;
        }
        match Command::new(oda_exe).arg(&in_dir).arg(&temp_dir).arg("ACAD2018").arg("DXF").arg("0").arg("1").output() {
            Ok(out) => {
                let oda_out = temp_dir.join(format!("{stem}.dxf"));
                log.push(format!("[ODA] {} -> {}", oda_exe.display(), brief_output(&out)));
                if oda_out.exists() {
                    let _ = std::fs::rename(&oda_out, &out_dxf);
                    if out_dxf.exists() { return Ok((out_dxf, format!("通过 ODA 转换 DWG 成功（{}）", oda_exe.display()))); }
                }
            }
            Err(e) => log.push(format!("[ODA] 启动 {} 失败: {e}", oda_exe.display())),
        }
    }

    // 2) AutoCAD Core Console (accoreconsole.exe)
    let (core_cands, acad_cands) = find_autocad_candidates(&mut log);
    if core_cands.is_empty() && acad_cands.is_empty() {
        log.push("[AutoCAD] 未找到 acad.exe / accoreconsole.exe（可设置环境变量 GCSP_ACAD_PATH 指向 acad.exe 或其所在目录）".into());
    }
    let scr_path = temp_dir.join("export_dxf.scr");
    let scr_content = format!("._SAVEAS\nDXF\n16\n\"{}\"\n._QUIT\n_Y\n", out_dxf.display());
    match std::fs::write(&scr_path, &scr_content) {
        Ok(()) => {
            for console_exe in &core_cands {
                match Command::new(console_exe).args(["/i", &dwg_path.to_string_lossy(), "/s", &scr_path.to_string_lossy(), "/l", "zh-CN"]).output() {
                    Ok(out) => {
                        log.push(format!("[accoreconsole] {} -> {}", console_exe.display(), brief_output(&out)));
                        if out_dxf.exists() { return Ok((out_dxf, format!("通过 AutoCAD Core Console 转换 DWG 成功（{}）", console_exe.display()))); }
                    }
                    Err(e) => log.push(format!("[accoreconsole] 启动 {} 失败: {e}", console_exe.display())),
                }
            }
            // 3) acad.exe 批处理脚本模式
            for acad_exe in &acad_cands {
                match Command::new(acad_exe).args([&dwg_path.to_string_lossy().to_string(), "/b", &scr_path.to_string_lossy().to_string()]).output() {
                    Ok(out) => {
                        log.push(format!("[acad /b] {} -> {}", acad_exe.display(), brief_output(&out)));
                        if out_dxf.exists() { return Ok((out_dxf, format!("通过 AutoCAD 批处理转换 DWG 成功（{}）", acad_exe.display()))); }
                    }
                    Err(e) => log.push(format!("[acad /b] 启动 {} 失败: {e}", acad_exe.display())),
                }
            }
        }
        Err(e) => log.push(format!("[AutoCAD] 写脚本文件 {} 失败: {e}", scr_path.display())),
    }

    // 4) 本机 AutoCAD COM（PowerShell）
    let dwg_esc = dwg_path.to_string_lossy().replace('\'', "''");
    let dxf_esc = out_dxf.to_string_lossy().replace('\'', "''");
    let ps_script = format!(
        r#"$ErrorActionPreference = 'Stop'
$acad = $null
try {{ $acad = [Runtime.InteropServices.Marshal]::GetActiveObject('AutoCAD.Application') }} catch {{}}
if (-not $acad) {{ $acad = New-Object -ComObject AutoCAD.Application }}
$doc = $acad.Documents.Open('{dwg_esc}', $true)
$doc.SaveAs('{dxf_esc}', 61)
$doc.Close($false)
"#
    );
    match Command::new("powershell").args(["-NoProfile", "-NonInteractive", "-Command", &ps_script]).output() {
        Ok(out) => {
            log.push(format!("[AutoCAD COM] powershell -> {}", brief_output(&out)));
            if out.status.success() && out_dxf.exists() {
                return Ok((out_dxf, "通过本机 AutoCAD COM 转换 DWG 成功".into()));
            }
        }
        Err(e) => log.push(format!("[AutoCAD COM] 启动 powershell 失败: {e}")),
    }

    // 详细日志写文件，界面只显示简短结论，避免状态栏被日志刷屏
    let log_path = temp_dir.join("dwg_convert.log");
    let _ = std::fs::write(&log_path, log.join("\n"));
    let found_any = !oda_cands.is_empty() || !core_cands.is_empty() || !acad_cands.is_empty();
    let reason = if found_any {
        "找到了转换程序但转换未成功"
    } else {
        "内置引擎未能解析此 DWG，且本机未检测到 AutoCAD / 天正 / ODA 转换程序"
    };
    Err(format!(
        "未能自动转换此 .dwg：{reason}。处理办法：① 在天正/AutoCAD 中打开该图纸，输入 LCZH 导出 T3/DXF(.dxf) 后再导入；② 或设置环境变量 GCSP_ACAD_PATH 指向 acad.exe、GCSP_ODA_PATH 指向 ODAFileConverter.exe 后重试。详细日志：{}",
        log_path.display()
    ))
}


pub fn load_cad_file(path: &Path) -> Result<CadDocument, String> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let display_name = path.file_name().and_then(|s| s.to_str()).unwrap_or("drawing").to_string();
    let sha = compute_file_sha256(path);

    let (dxf_path, note) = if ext == "dwg" {
        convert_dwg_to_temp_dxf(path)?
    } else if ext == "dxf" {
        (path.to_path_buf(), "标准 DXF 图纸".into())
    } else {
        return Err("仅支持导入 .dwg 或 .dxf 格式图纸".into());
    };

    let drawing = Drawing::load_file(&dxf_path)
        .map_err(|e| format!("DXF 解析失败（建议在 AutoCAD 中另存为 2013/2018 DXF）: {e}"))?;

    let mut primitives = Vec::new();
    let mut layers: BTreeMap<String, LayerStat> = BTreeMap::new();
    let mut diag = ImportDiagnostics::default();
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);

    let mut expand_pt = |x: f64, y: f64| {
        if x.is_finite() && y.is_finite() { min_x = min_x.min(x); min_y = min_y.min(y); max_x = max_x.max(x); max_y = max_y.max(y); }
    };

    let mut raw_count = 0usize;
    for entity in drawing.entities() {
        raw_count += 1;
        let layer_name = if entity.common.layer.trim().is_empty() { "0".to_string() } else { entity.common.layer.clone() };
        let color_idx = entity.common.color.index().unwrap_or(7) as i16;
        let stat = layers.entry(layer_name.clone()).or_insert_with(|| LayerStat { layer_name: layer_name.clone(), visible: true, ..Default::default() });
        stat.entity_count += 1;

        match &entity.specific {
            EntityType::Line(line) => {
                diag.geometry_count += 1;
                stat.total_length_raw += ((line.p2.x - line.p1.x).powi(2) + (line.p2.y - line.p1.y).powi(2)).sqrt();
                expand_pt(line.p1.x, line.p1.y); expand_pt(line.p2.x, line.p2.y);
                primitives.push(CadPrimitive::Line { layer: layer_name, x1: line.p1.x, y1: line.p1.y, x2: line.p2.x, y2: line.p2.y, color_idx });
            }
            EntityType::LwPolyline(poly) => {
                diag.geometry_count += 1;
                let pts: Vec<(f64, f64)> = poly.vertices.iter().map(|v| (v.x, v.y)).collect();
                let bulges: Vec<f64> = poly.vertices.iter().map(|v| v.bulge).collect();
                if pts.len() >= 2 {
                    let closed = poly.is_closed();
                    let path = tessellate(&pts, &bulges, closed);
                    for &(x, y) in &path { expand_pt(x, y); }
                    let (peri, area) = calc_poly_metrics(&pts, &bulges, closed);
                    stat.total_length_raw += peri;
                    if closed && area > 1e-6 {
                        diag.closed_count += 1;
                        stat.closed_regions.push(ClosedRegionItem::new(layer_name.clone(), area, peri, polygon_centroid(&path), points_bounds(&path)));
                    }
                    primitives.push(CadPrimitive::Polyline { layer: layer_name, pts, closed, color_idx, bulges });
                }
            }
            EntityType::Polyline(poly) => {
                diag.geometry_count += 1;
                let pts: Vec<(f64, f64)> = poly.vertices().map(|v| (v.location.x, v.location.y)).collect();
                let bulges: Vec<f64> = poly.vertices().map(|v| v.bulge).collect();
                if pts.len() >= 2 {
                    let closed = poly.is_closed();
                    let path = tessellate(&pts, &bulges, closed);
                    for &(x, y) in &path { expand_pt(x, y); }
                    let (peri, area) = calc_poly_metrics(&pts, &bulges, closed);
                    stat.total_length_raw += peri;
                    if closed && area > 1e-6 {
                        diag.closed_count += 1;
                        stat.closed_regions.push(ClosedRegionItem::new(layer_name.clone(), area, peri, polygon_centroid(&path), points_bounds(&path)));
                    }
                    primitives.push(CadPrimitive::Polyline { layer: layer_name, pts, closed, color_idx, bulges });
                }
            }
            EntityType::Circle(c) => {
                diag.geometry_count += 1; diag.closed_count += 1;
                expand_pt(c.center.x - c.radius, c.center.y - c.radius); expand_pt(c.center.x + c.radius, c.center.y + c.radius);
                let peri = 2.0 * std::f64::consts::PI * c.radius;
                let area = std::f64::consts::PI * c.radius * c.radius;
                stat.total_length_raw += peri;
                stat.closed_regions.push(ClosedRegionItem::new(layer_name.clone(), area, peri,
                    (c.center.x, c.center.y),
                    (c.center.x - c.radius, c.center.y - c.radius, c.center.x + c.radius, c.center.y + c.radius)));
                primitives.push(CadPrimitive::Circle { layer: layer_name, cx: c.center.x, cy: c.center.y, r: c.radius, color_idx });
            }
            EntityType::Arc(a) => {
                diag.geometry_count += 1;
                expand_pt(a.center.x - a.radius, a.center.y - a.radius); expand_pt(a.center.x + a.radius, a.center.y + a.radius);
                let mut sweep = (a.end_angle - a.start_angle).rem_euclid(360.0);
                if sweep <= 0.0 { sweep = 360.0; }
                stat.total_length_raw += a.radius * sweep.to_radians();
                primitives.push(CadPrimitive::Arc { layer: layer_name, cx: a.center.x, cy: a.center.y, r: a.radius, start_deg: a.start_angle, end_deg: a.end_angle, color_idx });
            }
            EntityType::Insert(ins) => {
                diag.block_count += 1;
                expand_pt(ins.location.x, ins.location.y);
                *stat.block_counts.entry(ins.name.clone()).or_insert(0) += 1;
            }
            EntityType::Text(_) | EntityType::MText(_) => {
                diag.text_count += 1;
                stat.text_count += 1;
            }
            _ => { diag.unsupported_count += 1; }
        }
    }

    for stat in layers.values_mut() {
        let blk_sum: usize = stat.block_counts.values().sum();
        stat.semantic = classify_layer_semantic(&stat.layer_name, stat.text_count, stat.total_length_raw, blk_sum);
        if stat.semantic == LayerSemantic::NonQuantifiable { diag.ignored_layer_count += 1; }
    }

    if !min_x.is_finite() || !max_x.is_finite() || (max_x - min_x).abs() < 1e-6 {
        min_x = 0.0; min_y = 0.0; max_x = 1000.0; max_y = 1000.0;
    }

    let final_note = if primitives.is_empty() && raw_count > 0 {
        format!("{note}（提示：未识别出标准几何线，若含天正代理实体，请在天正执行 LCZH 转 T3 后导入）")
    } else { note };

    let full_bounds = (min_x, min_y, max_x, max_y);
    let view_bounds = robust_view_bounds(&primitives, full_bounds);
    Ok(CadDocument {
        display_name, source_sha256: sha, primitives, layers,
        bounds: full_bounds, view_bounds: Some(view_bounds),
        raw_entity_count: raw_count, diagnostics: diag, note: final_note,
    })
}

/// 内置示例图纸（无需找 DXF，一键体验 导入 -> 取量 -> 持久化 -> 反向定位高亮 闭环！）
pub fn build_demo_drawing() -> CadDocument {
    let mut layers = BTreeMap::new();
    let primitives = vec![
        CadPrimitive::Polyline { layer: "ROOM".into(), pts: vec![(0.0, 0.0), (5400.0, 0.0), (5400.0, 4200.0), (0.0, 4200.0)], closed: true, color_idx: 4, bulges: vec![] },
        CadPrimitive::Polyline { layer: "ROOM".into(), pts: vec![(5400.0, 0.0), (9000.0, 0.0), (9000.0, 4200.0), (5400.0, 4200.0)], closed: true, color_idx: 4, bulges: vec![] },
        CadPrimitive::Line { layer: "WALL".into(), x1: 0.0, y1: 0.0, x2: 9000.0, y2: 0.0, color_idx: 7 },
        CadPrimitive::Line { layer: "WALL".into(), x1: 0.0, y1: 4200.0, x2: 9000.0, y2: 4200.0, color_idx: 7 },
        CadPrimitive::Line { layer: "WALL".into(), x1: 0.0, y1: 0.0, x2: 0.0, y2: 4200.0, color_idx: 7 },
        CadPrimitive::Line { layer: "WALL".into(), x1: 5400.0, y1: 0.0, x2: 5400.0, y2: 4200.0, color_idx: 7 },
        CadPrimitive::Line { layer: "WALL".into(), x1: 9000.0, y1: 0.0, x2: 9000.0, y2: 4200.0, color_idx: 7 },
        CadPrimitive::Circle { layer: "COLUMN".into(), cx: 1200.0, cy: 1200.0, r: 250.0, color_idx: 1 },
        CadPrimitive::Circle { layer: "COLUMN".into(), cx: 7800.0, cy: 3000.0, r: 250.0, color_idx: 1 },
    ];
    layers.insert("ROOM".into(), LayerStat {
        layer_name: "ROOM".into(), entity_count: 2, text_count: 0, total_length_raw: 34800.0,
        closed_regions: vec![
            ClosedRegionItem::new("ROOM".into(), 5400.0 * 4200.0, 19200.0, (2700.0, 2100.0), (0.0, 0.0, 5400.0, 4200.0)),
            ClosedRegionItem::new("ROOM".into(), 3600.0 * 4200.0, 15600.0, (7200.0, 2100.0), (5400.0, 0.0, 9000.0, 4200.0)),
        ],
        block_counts: BTreeMap::new(), visible: true, semantic: LayerSemantic::Quantifiable,
    });
    layers.insert("WALL".into(), LayerStat {
        layer_name: "WALL".into(), entity_count: 5, text_count: 0, total_length_raw: 30600.0,
        closed_regions: Vec::new(), block_counts: BTreeMap::new(), visible: true, semantic: LayerSemantic::Quantifiable,
    });
    layers.insert("COLUMN".into(), LayerStat {
        layer_name: "COLUMN".into(), entity_count: 2, text_count: 0, total_length_raw: 3141.6,
        closed_regions: vec![
            ClosedRegionItem::new("COLUMN".into(), 196349.5, 1570.8, (1200.0, 1200.0), (950.0, 950.0, 1450.0, 1450.0)),
            ClosedRegionItem::new("COLUMN".into(), 196349.5, 1570.8, (7800.0, 3000.0), (7550.0, 2750.0, 8050.0, 3250.0)),
        ],
        block_counts: BTreeMap::new(), visible: true, semantic: LayerSemantic::Quantifiable,
    });
    let mut door_blk = BTreeMap::new();
    door_blk.insert("DOOR_900".into(), 2);
    layers.insert("DOOR".into(), LayerStat {
        layer_name: "DOOR".into(), entity_count: 2, text_count: 0, total_length_raw: 0.0,
        closed_regions: Vec::new(), block_counts: door_blk, visible: true, semantic: LayerSemantic::Quantifiable,
    });
    layers.insert("NOTE_文字说明".into(), LayerStat {
        layer_name: "NOTE_文字说明".into(), entity_count: 4, text_count: 4, total_length_raw: 0.0,
        closed_regions: Vec::new(), block_counts: BTreeMap::new(), visible: true, semantic: LayerSemantic::NonQuantifiable,
    });
    CadDocument {
        display_name: "内置示例-两室户型平面.dxf".into(),
        source_sha256: "demo-sample-v1".into(),
        primitives, layers,
        bounds: (0.0, 0.0, 9000.0, 4200.0),
        view_bounds: Some((0.0, 0.0, 9000.0, 4200.0)),
        raw_entity_count: 15,
        diagnostics: ImportDiagnostics { geometry_count: 9, closed_count: 4, block_count: 2, text_count: 4, ignored_layer_count: 1, unsupported_count: 0 },
        note: "内置示例图纸（单位 mm）".into(),
    }
}

/// 返回 (周长, 面积)。圆弧段按解析公式计算（弧长 + 弓形面积），不做折线近似。
pub fn calc_poly_metrics(pts: &[(f64, f64)], bulges: &[f64], closed: bool) -> (f64, f64) {
    let n = pts.len();
    if n < 2 { return (0.0, 0.0); }
    let segs = if closed { n } else { n - 1 };
    let (mut peri, mut twice_chord_area, mut arc_area) = (0.0, 0.0, 0.0);
    for i in 0..segs {
        let (p, q) = (pts[i], pts[(i + 1) % n]);
        let chord = (q.0 - p.0).hypot(q.1 - p.1);
        twice_chord_area += p.0 * q.1 - q.0 * p.1;
        let b = bulges.get(i).copied().unwrap_or(0.0);
        if b.abs() < 1e-12 || chord < 1e-12 { peri += chord; continue; }
        let theta = 4.0 * b.atan(); // 带符号圆心角
        let r = chord * (1.0 + b * b) / (4.0 * b.abs());
        peri += r * theta.abs();
        arc_area += 0.5 * r * r * (theta - theta.sin());
    }
    let area = if closed { (0.5 * twice_chord_area + arc_area).abs() } else { 0.0 };
    (peri, area)
}

/// 把带凸度的多段线离散为折线（每段圆心角不超过 2°）。
/// 只用于显示、范围和标注位置，算量一律用 calc_poly_metrics。
pub fn tessellate(pts: &[(f64, f64)], bulges: &[f64], closed: bool) -> Vec<(f64, f64)> {
    let n = pts.len();
    if n < 2 { return pts.to_vec(); }
    let segs = if closed { n } else { n - 1 };
    let mut out = Vec::with_capacity(n);
    for i in 0..segs {
        let (p, q) = (pts[i], pts[(i + 1) % n]);
        out.push(p);
        let b = bulges.get(i).copied().unwrap_or(0.0);
        let (dx, dy) = (q.0 - p.0, q.1 - p.1);
        if b.abs() < 1e-12 || dx.hypot(dy) < 1e-12 { continue; }
        // 圆心 = 弦中点沿左法向偏移 (1-b²)/(4b) 倍弦长
        let k = (1.0 - b * b) / (4.0 * b);
        let (cx, cy) = ((p.0 + q.0) * 0.5 - dy * k, (p.1 + q.1) * 0.5 + dx * k);
        let (a0, r) = ((p.1 - cy).atan2(p.0 - cx), (p.0 - cx).hypot(p.1 - cy));
        let theta = 4.0 * b.atan();
        let steps = (theta.abs() / 2.0_f64.to_radians()).ceil().max(1.0) as usize;
        for s in 1..steps {
            let a = a0 + theta * s as f64 / steps as f64;
            out.push((cx + r * a.cos(), cy + r * a.sin()));
        }
    }
    if !closed { out.push(pts[n - 1]); }
    out
}


// ---------- v1.2.0 图纸交互：稳健范围 / 闭合环编号 / 定位 / 拾取 ----------

pub fn points_bounds(pts: &[(f64, f64)]) -> (f64, f64, f64, f64) {
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    for &(x, y) in pts {
        if x.is_finite() && y.is_finite() {
            min_x = min_x.min(x); min_y = min_y.min(y); max_x = max_x.max(x); max_y = max_y.max(y);
        }
    }
    if min_x.is_finite() { (min_x, min_y, max_x, max_y) } else { (0.0, 0.0, 0.0, 0.0) }
}

/// 多边形质心（鞋带公式），退化时用顶点平均
pub fn polygon_centroid(pts: &[(f64, f64)]) -> (f64, f64) {
    if pts.is_empty() { return (0.0, 0.0); }
    let (mut a2, mut cx, mut cy) = (0.0, 0.0, 0.0);
    for i in 0..pts.len() {
        let (x1, y1) = pts[i];
        let (x2, y2) = pts[(i + 1) % pts.len()];
        let cross = x1 * y2 - x2 * y1;
        a2 += cross;
        cx += (x1 + x2) * cross;
        cy += (y1 + y2) * cross;
    }
    if a2.abs() < 1e-9 {
        let n = pts.len() as f64;
        return (pts.iter().map(|p| p.0).sum::<f64>() / n, pts.iter().map(|p| p.1).sum::<f64>() / n);
    }
    (cx / (3.0 * a2), cy / (3.0 * a2))
}

fn primitive_sample_points(prim: &CadPrimitive, out: &mut Vec<(f64, f64)>) {
    match prim {
        CadPrimitive::Line { x1, y1, x2, y2, .. } => {
            out.push((*x1, *y1)); out.push((*x2, *y2)); out.push(((x1 + x2) * 0.5, (y1 + y2) * 0.5));
        }
        CadPrimitive::Polyline { pts, bulges, closed, .. } => {
            let pts = tessellate(pts, bulges, *closed);
            // 长多段线抽样，避免单条线主导分位数
            let step = (pts.len() / 16).max(1);
            for p in pts.iter().step_by(step) { out.push(*p); }
            if let Some(last) = pts.last() { out.push(*last); }
        }
        CadPrimitive::Circle { cx, cy, r, .. } | CadPrimitive::Arc { cx, cy, r, .. } => {
            out.push((*cx, *cy)); out.push((cx - r, cy - r)); out.push((cx + r, cy + r));
        }
    }
}

fn quantile(sorted: &[f64], q: f64) -> f64 {
    if sorted.is_empty() { return 0.0; }
    let idx = (q * (sorted.len() - 1) as f64).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

/// 稳健主体范围：用图元采样点的分位数 + IQR 围栏裁掉远离主体的离群图元
/// （图框、远处标注、坐标异常点等），避免主体图纸在画布上缩成一小团。
/// 全图范围仍保留在 CadDocument.bounds，界面可切「全范围」查看。
pub fn robust_view_bounds(primitives: &[CadPrimitive], full: (f64, f64, f64, f64)) -> (f64, f64, f64, f64) {
    let mut pts: Vec<(f64, f64)> = Vec::new();
    for prim in primitives { primitive_sample_points(prim, &mut pts); }
    pts.retain(|(x, y)| x.is_finite() && y.is_finite() && x.abs() < 1e9 && y.abs() < 1e9);
    if pts.len() < 20 { return full; }
    let mut xs: Vec<f64> = pts.iter().map(|p| p.0).collect();
    let mut ys: Vec<f64> = pts.iter().map(|p| p.1).collect();
    xs.sort_by(|a, b| a.partial_cmp(b).unwrap());
    ys.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let fence = |v: &[f64]| -> (f64, f64) {
        let (q1, q3) = (quantile(v, 0.25), quantile(v, 0.75));
        let iqr = (q3 - q1).max(1e-9);
        // 2 倍 IQR 围栏：比经典 1.5 倍宽，主体边缘不被切，远处离群点仍被裁掉。
        // 不用高分位数兜底——离群点本身就会污染 99% 分位数。
        (q1 - 2.0 * iqr, q3 + 2.0 * iqr)
    };
    let (fx0, fx1) = fence(&xs);
    let (fy0, fy1) = fence(&ys);
    // 在围栏内的采样点求实际范围
    let inside: Vec<(f64, f64)> = pts.into_iter()
        .filter(|(x, y)| *x >= fx0 && *x <= fx1 && *y >= fy0 && *y <= fy1).collect();
    if inside.len() < 10 { return full; }
    let b = points_bounds(&inside);
    // 裁剪结果若与全图几乎一样或退化，直接用全图
    if (b.2 - b.0) < 1e-6 || (b.3 - b.1) < 1e-6 { return full; }
    b
}

/// 闭合环全局编号引用：编号跨图层统一递增（#1 #2 …），
/// 画布徽章、右侧量测列表、计算书来源标签共用同一编号，一一对应。
#[derive(Debug, Clone, PartialEq)]
pub struct ClosedRegionRef {
    pub number: usize,
    pub layer: String,
    pub region_index: usize,
    pub center: (f64, f64),
    pub bounds: (f64, f64, f64, f64),
    pub area_raw: f64,
    pub perimeter_raw: f64,
    /// 所属图层的构件类别（墙/柱/梁…），列表与徽章着色用
    pub category: ComponentCategory,
}

pub fn closed_region_refs(doc: &CadDocument) -> Vec<ClosedRegionRef> {
    let mut out = Vec::new();
    let mut n = 0usize;
    for (lname, stat) in &doc.layers {
        for (ri, reg) in stat.closed_regions.iter().enumerate() {
            n += 1;
            out.push(ClosedRegionRef {
                number: n, layer: lname.clone(), region_index: ri,
                center: reg.center, bounds: reg.bounds,
                area_raw: reg.area_raw, perimeter_raw: reg.perimeter_raw,
                category: classify_layer_category(lname),
            });
        }
    }
    out
}

pub fn region_global_number(doc: &CadDocument, layer: &str, region_index: usize) -> Option<usize> {
    closed_region_refs(doc).into_iter()
        .find(|r| r.layer == layer && r.region_index == region_index)
        .map(|r| r.number)
}

/// 某图层全部图元的范围（定位缩放用）
pub fn layer_bounds(doc: &CadDocument, layer: &str) -> Option<(f64, f64, f64, f64)> {
    let mut pts: Vec<(f64, f64)> = Vec::new();
    for prim in &doc.primitives {
        let l = match prim {
            CadPrimitive::Line { layer, .. } | CadPrimitive::Polyline { layer, .. }
            | CadPrimitive::Circle { layer, .. } | CadPrimitive::Arc { layer, .. } => layer.as_str(),
        };
        if l == layer { primitive_sample_points(prim, &mut pts); }
    }
    if pts.is_empty() { None } else { Some(points_bounds(&pts)) }
}

/// 范围外扩（定位时留边距）：按跨度比例外扩并保证最小跨度，避免小环放大过头
pub fn pad_bounds(b: (f64, f64, f64, f64), frac: f64, min_span: f64) -> (f64, f64, f64, f64) {
    let (cx, cy) = ((b.0 + b.2) * 0.5, (b.1 + b.3) * 0.5);
    let sx = ((b.2 - b.0) * (1.0 + 2.0 * frac)).max(min_span);
    let sy = ((b.3 - b.1) * (1.0 + 2.0 * frac)).max(min_span);
    (cx - sx * 0.5, cy - sy * 0.5, cx + sx * 0.5, cy + sy * 0.5)
}

/// 点击拾取：找距点击点最近的闭合环（点在环范围内距离为 0），
/// max_dist 为图纸坐标容差；同距时优先面积小的（内环优先于外环）。
pub fn nearest_closed_region(doc: &CadDocument, wx: f64, wy: f64, max_dist: f64) -> Option<ClosedRegionRef> {
    let mut best: Option<(f64, ClosedRegionRef)> = None;
    for r in closed_region_refs(doc) {
        if !doc.layers.get(&r.layer).map(|l| l.visible).unwrap_or(true) { continue; }
        let dx = (r.bounds.0 - wx).max(wx - r.bounds.2).max(0.0);
        let dy = (r.bounds.1 - wy).max(wy - r.bounds.3).max(0.0);
        let dist = (dx * dx + dy * dy).sqrt();
        if dist > max_dist { continue; }
        let better = match &best {
            None => true,
            Some((bd, br)) => dist < bd - 1e-9 || ((dist - bd).abs() <= 1e-9 && r.area_raw < br.area_raw),
        };
        if better { best = Some((dist, r)); }
    }
    best.map(|(_, r)| r)
}

/// 渲染选项：focus_bounds 有值时画布缩放定位到该范围（闭合环/图层/全图）
#[derive(Debug, Clone, Default)]
pub struct CadRenderOptions {
    pub zoom: f64,
    pub pan_x_frac: f64,
    pub pan_y_frac: f64,
    pub highlight_layer: Option<String>,
    pub focus_bounds: Option<(f64, f64, f64, f64)>,
    /// 选中的闭合环 (图层, 环序号)：画红色徽章 + 范围框
    pub selected_region: Option<(String, usize)>,
    pub show_region_badges: bool,
    /// 类别筛选：Some(墙) 时只突出墙体，其余压到极淡；None=全部按类别着色
    pub category_filter: Option<ComponentCategory>,
    /// 拖拽中快速预览：关抗锯齿、降圆弧段数、只画选中徽章，松手后全量重绘
    pub fast_preview: bool,
}

/// 画布变换：返回 (scale, 世界中心)；渲染与点击反算共用，保证坐标一致
pub fn view_transform(
    doc: &CadDocument, width: u32, height: u32, opts: &CadRenderOptions,
) -> (f64, (f64, f64)) {
    let base = opts.focus_bounds.unwrap_or_else(|| doc.effective_view_bounds());
    let span_x = (base.2 - base.0).max(1.0);
    let span_y = (base.3 - base.1).max(1.0);
    let pad = 32.0;
    let zoom = if opts.zoom <= 0.0 { 1.0 } else { opts.zoom };
    let scale = ((width as f64 - 2.0 * pad) / span_x).min((height as f64 - 2.0 * pad) / span_y) * zoom.clamp(0.2, 25.0);
    let center = ((base.0 + base.2) * 0.5 + opts.pan_x_frac * span_x,
                  (base.1 + base.3) * 0.5 + opts.pan_y_frac * span_y);
    (scale, center)
}

/// 画布像素坐标 -> 图纸世界坐标（点击拾取反算）
pub fn screen_to_world(
    doc: &CadDocument, width: u32, height: u32, opts: &CadRenderOptions, sx: f64, sy: f64,
) -> (f64, f64) {
    let (scale, (cx_w, cy_w)) = view_transform(doc, width, height, opts);
    (cx_w + (sx - width as f64 * 0.5) / scale, cy_w - (sy - height as f64 * 0.5) / scale)
}

fn aci_to_rgba(idx: i16) -> (u8, u8, u8) {
    match idx {
        1 => (240, 82, 82), 2 => (245, 210, 66), 3 => (78, 201, 110),
        4 => (78, 201, 214), 5 => (86, 156, 245), 6 => (214, 112, 214),
        8 | 9 => (145, 152, 165), _ => (220, 226, 236),
    }
}

pub fn render_cad_preview_png(
    doc: &CadDocument, out_png: &Path, width: u32, height: u32,
    zoom: f64, pan_x_frac: f64, pan_y_frac: f64, highlight_layer: Option<&str>,
) -> Result<(), String> {
    let opts = CadRenderOptions {
        zoom, pan_x_frac, pan_y_frac,
        highlight_layer: highlight_layer.map(|s| s.to_string()),
        focus_bounds: None, selected_region: None, show_region_badges: true,
        category_filter: None, fast_preview: false,
    };
    render_cad_preview_png_ex(doc, out_png, width, height, &opts)
}

pub fn render_cad_preview_png_ex(
    doc: &CadDocument, out_png: &Path, width: u32, height: u32, opts: &CadRenderOptions,
) -> Result<(), String> {
    let mut pixmap = tiny_skia::Pixmap::new(width, height).ok_or("创建画布失败")?;
    pixmap.fill(tiny_skia::Color::from_rgba8(22, 26, 34, 255));

    let visible_layers: HashSet<&str> = doc.layers.iter().filter(|(_, l)| l.visible).map(|(k, _)| k.as_str()).collect();
    let highlight_layer = opts.highlight_layer.as_deref();
    let (scale, (cx_w, cy_w)) = view_transform(doc, width, height, opts);
    let (cx_s, cy_s) = (width as f64 * 0.5, height as f64 * 0.5);
    let to_s = |wx: f64, wy: f64| -> (f32, f32) { ((cx_s + (wx - cx_w) * scale) as f32, (cy_s - (wy - cy_w) * scale) as f32) };

    // 图层 -> 类别缓存，避免每个图元重复分类
    let layer_cat: std::collections::HashMap<&str, ComponentCategory> = doc.layers.keys()
        .map(|k| (k.as_str(), classify_layer_category(k))).collect();
    let (vw, vh) = (width as f32, height as f32);
    for prim in &doc.primitives {
        let (layer, color_idx) = match prim {
            CadPrimitive::Line { layer, color_idx, .. } | CadPrimitive::Polyline { layer, color_idx, .. }
            | CadPrimitive::Circle { layer, color_idx, .. } | CadPrimitive::Arc { layer, color_idx, .. } => (layer.as_str(), *color_idx),
        };
        if !visible_layers.contains(layer) { continue; }
        let cat = layer_cat.get(layer).copied().unwrap_or(ComponentCategory::Other);
        let is_hl = highlight_layer == Some(layer);
        let filtered_out = opts.category_filter.map(|f| f != cat).unwrap_or(false);
        // 着色优先级：追溯高亮 > 类别筛选压暗 > 类别色（墙/柱加粗醒目，轴线/标注压暗）
        let (r, g, b, alpha, w) = if is_hl {
            (251, 191, 36, 255, 3.6) // 琥珀金高亮所追溯图层
        } else if filtered_out {
            let (r0, g0, b0) = cat.color_rgb();
            (r0, g0, b0, 22, 0.8) // 筛选外类别极淡，只留方位参照
        } else if highlight_layer.is_some() {
            let (r0, g0, b0) = cat.color_rgb();
            (r0, g0, b0, 110, 1.0)
        } else {
            let (r0, g0, b0) = cat.color_rgb();
            match cat {
                ComponentCategory::Wall => (r0, g0, b0, 255, 2.6),
                ComponentCategory::Column => (r0, g0, b0, 255, 2.8),
                ComponentCategory::Beam => (r0, g0, b0, 240, 1.9),
                ComponentCategory::DoorWindow => (r0, g0, b0, 235, 1.6),
                ComponentCategory::Axis | ComponentCategory::Annotation => (r0, g0, b0, 130, 0.9),
                ComponentCategory::Other => { let (a, bb, c) = aci_to_rgba(color_idx); (a, bb, c, 200, 1.2) }
            }
        };
        let mut paint = tiny_skia::Paint::default();
        paint.set_color(tiny_skia::Color::from_rgba8(r, g, b, alpha));
        paint.anti_alias = !opts.fast_preview;
        let stroke = tiny_skia::Stroke { width: w, ..Default::default() };

        let mut pb = tiny_skia::PathBuilder::new();
        match prim {
            CadPrimitive::Line { x1, y1, x2, y2, .. } => { let p1 = to_s(*x1, *y1); let p2 = to_s(*x2, *y2); pb.move_to(p1.0, p1.1); pb.line_to(p2.0, p2.1); }
            CadPrimitive::Polyline { pts, closed, bulges, .. } => {
                let pts = tessellate(pts, bulges, *closed);
                if let Some((x0, y0)) = pts.first() {
                    let p0 = to_s(*x0, *y0); pb.move_to(p0.0, p0.1);
                    for &(x, y) in pts.iter().skip(1) { let p = to_s(x, y); pb.line_to(p.0, p.1); }
                    if *closed { pb.close(); }
                }
            }
            CadPrimitive::Circle { cx, cy, r, .. } => {
                let seg = if opts.fast_preview { 14 } else { 36 };
                for i in 0..=seg {
                    let ang = (i as f64) * 2.0 * std::f64::consts::PI / seg as f64;
                    let p = to_s(cx + r * ang.cos(), cy + r * ang.sin());
                    if i == 0 { pb.move_to(p.0, p.1); } else { pb.line_to(p.0, p.1); }
                }
                pb.close();
            }
            CadPrimitive::Arc { cx, cy, r, start_deg, end_deg, .. } => {
                let mut sweep = (end_deg - start_deg).rem_euclid(360.0);
                if sweep <= 0.0 { sweep = 360.0; }
                let seg = if opts.fast_preview { 10 } else { 24 };
                for i in 0..=seg {
                    let ang = (start_deg + sweep * (i as f64) / seg as f64).to_radians();
                    let p = to_s(cx + r * ang.cos(), cy + r * ang.sin());
                    if i == 0 { pb.move_to(p.0, p.1); } else { pb.line_to(p.0, p.1); }
                }
            }
        }
        if let Some(path) = pb.finish() {
            // 视口裁剪：完全在画布外的图元跳过绘制（大图拖拽/放大时省大量绘制）
            let bb = path.bounds();
            if bb.right() < -40.0 || bb.bottom() < -40.0 || bb.left() > vw + 40.0 || bb.top() > vh + 40.0 { continue; }
            // 墙/柱闭合轮廓半透明填充，一眼认出构件实体
            let is_closed_poly = matches!(prim, CadPrimitive::Polyline { closed: true, .. })
                || matches!(prim, CadPrimitive::Circle { .. });
            if is_closed_poly && !filtered_out && matches!(cat, ComponentCategory::Wall | ComponentCategory::Column) {
                let mut fill = tiny_skia::Paint::default();
                fill.set_color(tiny_skia::Color::from_rgba8(r, g, b, if is_hl { 70 } else { 46 }));
                fill.anti_alias = !opts.fast_preview;
                pixmap.fill_path(&path, &fill, tiny_skia::FillRule::Winding, tiny_skia::Transform::identity(), None);
            }
            pixmap.stroke_path(&path, &paint, &stroke, tiny_skia::Transform::identity(), None);
        }
    }

    // 闭合环编号徽章：编号与右侧量测列表、计算书来源标签一一对应
    if opts.show_region_badges {
        let refs = closed_region_refs(doc);
        // 环太多时只画选中的，避免徽章糊成一片
        let draw_all = refs.len() <= 300 && !opts.fast_preview;
        for r in &refs {
            if !visible_layers.contains(r.layer.as_str()) { continue; }
            let is_sel = opts.selected_region.as_ref()
                .map(|(l, i)| l == &r.layer && *i == r.region_index).unwrap_or(false);
            if !draw_all && !is_sel { continue; }
            let (sx, sy) = to_s(r.center.0, r.center.1);
            if sx < -20.0 || sy < -20.0 || sx > width as f32 + 20.0 || sy > height as f32 + 20.0 { continue; }
            if is_sel {
                // 选中环范围框
                let p1 = to_s(r.bounds.0, r.bounds.3);
                let p2 = to_s(r.bounds.2, r.bounds.1);
                let mut pb = tiny_skia::PathBuilder::new();
                pb.move_to(p1.0, p1.1); pb.line_to(p2.0, p1.1); pb.line_to(p2.0, p2.1); pb.line_to(p1.0, p2.1); pb.close();
                if let Some(path) = pb.finish() {
                    let mut paint = tiny_skia::Paint::default();
                    paint.set_color(tiny_skia::Color::from_rgba8(248, 113, 113, 255));
                    paint.anti_alias = true;
                    pixmap.stroke_path(&path, &paint, &tiny_skia::Stroke { width: 2.4, ..Default::default() }, tiny_skia::Transform::identity(), None);
                }
            }
            draw_number_badge(&mut pixmap, sx, sy, r.number, is_sel, r.category.color_rgb());
        }
    }
    pixmap.save_png(out_png).map_err(|e| format!("保存图纸预览图失败: {e}"))?;
    Ok(())
}

/// 编号徽章：实心圆 + 白描边 + 七段数码管式数字（tiny-skia 无字体时的矢量画法）
fn draw_number_badge(pixmap: &mut tiny_skia::Pixmap, cx: f32, cy: f32, number: usize, selected: bool, cat_rgb: (u8, u8, u8)) {
    let digits: Vec<u8> = number.to_string().bytes().map(|b| b - b'0').collect();
    let dw = 6.5f32; // 单个数字宽
    let dh = 11.0f32; // 数字高
    let total_w = dw * digits.len() as f32 + 2.0 * (digits.len().saturating_sub(1)) as f32;
    let radius = (total_w * 0.5 + 5.0).max(11.0) * if selected { 1.25 } else { 1.0 };
    // 圆底
    let mut pb = tiny_skia::PathBuilder::new();
    pb.push_circle(cx, cy, radius);
    if let Some(path) = pb.finish() {
        let mut paint = tiny_skia::Paint::default();
        paint.set_color(if selected {
            tiny_skia::Color::from_rgba8(220, 38, 38, 255)
        } else {
            // 徽章底色=构件类别色（墙橙/柱品红/梁蓝…），与图元着色一致
            tiny_skia::Color::from_rgba8(cat_rgb.0, cat_rgb.1, cat_rgb.2, 240)
        });
        paint.anti_alias = true;
        pixmap.fill_path(&path, &paint, tiny_skia::FillRule::Winding, tiny_skia::Transform::identity(), None);
        let mut ring = tiny_skia::Paint::default();
        ring.set_color(tiny_skia::Color::from_rgba8(255, 255, 255, 255));
        ring.anti_alias = true;
        pixmap.stroke_path(&path, &ring, &tiny_skia::Stroke { width: 1.8, ..Default::default() }, tiny_skia::Transform::identity(), None);
    }
    // 数字（七段：a b c d e f g）
    const SEGS: [[bool; 7]; 10] = [
        [true, true, true, true, true, true, false],    // 0
        [false, true, true, false, false, false, false], // 1
        [true, true, false, true, true, false, true],    // 2
        [true, true, true, true, false, false, true],    // 3
        [false, true, true, false, false, true, true],   // 4
        [true, false, true, true, false, true, true],    // 5
        [true, false, true, true, true, true, true],     // 6
        [true, true, true, false, false, false, false],  // 7
        [true, true, true, true, true, true, true],      // 8
        [true, true, true, true, false, true, true],     // 9
    ];
    let scale_d = if selected { 1.25 } else { 1.0 };
    let (dw, dh) = (dw * scale_d, dh * scale_d);
    let total_w = total_w * scale_d;
    let mut paint = tiny_skia::Paint::default();
    paint.set_color(tiny_skia::Color::from_rgba8(255, 255, 255, 255));
    paint.anti_alias = true;
    let stroke = tiny_skia::Stroke { width: 1.7 * scale_d, ..Default::default() };
    for (i, d) in digits.iter().enumerate() {
        let x0 = cx - total_w * 0.5 + i as f32 * (dw + 2.0 * scale_d);
        let y0 = cy - dh * 0.5;
        let (xm, ym, x1, y1) = (x0 + dw, y0 + dh * 0.5, x0 + dw, y0 + dh);
        let seg_pts: [((f32, f32), (f32, f32)); 7] = [
            ((x0, y0), (xm, y0)),       // a 上
            ((xm, y0), (x1, ym)),       // b 右上
            ((x1, ym), (x1, y1)),       // c 右下
            ((x0, y1), (xm, y1)),       // d 下
            ((x0, ym), (x0, y1)),       // e 左下
            ((x0, y0), (x0, ym)),       // f 左上
            ((x0, ym), (xm, ym)),       // g 中
        ];
        for (on, (p1, p2)) in SEGS[*d as usize].iter().zip(seg_pts.iter()) {
            if !on { continue; }
            let mut pb = tiny_skia::PathBuilder::new();
            pb.move_to(p1.0, p1.1); pb.line_to(p2.0, p2.1);
            if let Some(path) = pb.finish() {
                pixmap.stroke_path(&path, &paint, &stroke, tiny_skia::Transform::identity(), None);
            }
        }
    }
}

/// 按构件类别汇总量测（生成构件计算式用）：只统计可计量图层，
/// 轴线/标注不参与。scale 为图纸单位->米换算（mm 图纸 0.001）。
#[derive(Debug, Clone, Default)]
pub struct CategorySummary {
    pub category: ComponentCategory,
    pub layers: Vec<String>,
    pub total_length_m: f64,
    pub closed_area_m2: f64,
    pub closed_perimeter_m: f64,
    pub region_count: usize,
    pub block_count: usize,
}
impl Default for ComponentCategory {
    fn default() -> Self { Self::Other }
}
pub fn category_summaries(doc: &CadDocument, scale: f64) -> Vec<CategorySummary> {
    let mut map: BTreeMap<ComponentCategory, CategorySummary> = BTreeMap::new();
    for (lname, stat) in &doc.layers {
        if stat.semantic != LayerSemantic::Quantifiable { continue; }
        let cat = classify_layer_category(lname);
        if matches!(cat, ComponentCategory::Axis | ComponentCategory::Annotation) { continue; }
        let e = map.entry(cat).or_insert_with(|| CategorySummary { category: cat, ..Default::default() });
        e.layers.push(lname.clone());
        e.total_length_m += stat.total_length_raw * scale;
        e.region_count += stat.closed_regions.len();
        e.block_count += stat.block_counts.values().sum::<usize>();
        for r in &stat.closed_regions {
            e.closed_area_m2 += r.area_raw * scale * scale;
            e.closed_perimeter_m += r.perimeter_raw * scale;
        }
    }
    map.into_values().filter(|c| c.total_length_m > 1e-6 || c.closed_area_m2 > 1e-6 || c.region_count > 0 || c.block_count > 0).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_paths_from_registry_text() {
        let text = "    AcadLocation    REG_SZ    D:\\Program Files\\Autodesk\\AutoCAD 2024\\acad.exe\r\n    中文路径 REG_SZ E:\\天正\\Tangent\\accoreconsole.exe\r\n";
        let found = extract_exe_paths(text, &["acad.exe", "accoreconsole.exe"]);
        assert!(found.iter().any(|p| p.to_string_lossy().contains("AutoCAD 2024")), "{found:?}");
        assert!(found.iter().any(|p| p.to_string_lossy().contains("accoreconsole")), "{found:?}");
    }

    #[test]
    fn dwg_convert_failure_returns_log() {
        // Linux 上没有 AutoCAD/ODA，应返回带尝试日志的错误而非吞错
        let fake = std::env::temp_dir().join("gcsp_fake_test.dwg");
        std::fs::write(&fake, b"not a dwg").unwrap();
        let err = convert_dwg_to_temp_dxf(&fake).expect_err("should fail without converters");
        assert!(err.contains("未能自动转换"), "{err}");
        assert!(err.contains("GCSP_ACAD_PATH"), "{err}");
    }

    #[test]
    fn robust_bounds_crops_far_outlier() {
        // 主体在 0..9000，另有一个远在 1e6 的离群点：主体范围不应被撑大
        let mut prims = Vec::new();
        for i in 0..40 {
            let x = (i % 10) as f64 * 1000.0;
            let y = (i / 10) as f64 * 1000.0;
            prims.push(CadPrimitive::Line { layer: "W".into(), x1: x, y1: y, x2: x + 500.0, y2: y + 500.0, color_idx: 7 });
        }
        prims.push(CadPrimitive::Line { layer: "X".into(), x1: 1e6, y1: 1e6, x2: 1e6 + 10.0, y2: 1e6, color_idx: 7 });
        let full = (0.0, 0.0, 1e6 + 10.0, 1e6);
        let view = robust_view_bounds(&prims, full);
        assert!(view.2 < 20000.0 && view.3 < 20000.0, "view={view:?}");
    }

    #[test]
    fn region_numbering_and_pick() {
        let doc = build_demo_drawing();
        let refs = closed_region_refs(&doc);
        // COLUMN(2) + ROOM(2)，按图层名序全局编号 1..4
        assert_eq!(refs.len(), 4);
        assert_eq!(refs[0].number, 1);
        assert_eq!(region_global_number(&doc, "ROOM", 1), Some(4));
        // 点在房间1中心附近应拾取到该环
        let hit = nearest_closed_region(&doc, 2700.0, 2100.0, 100.0).expect("hit");
        assert_eq!(hit.layer, "ROOM");
        assert_eq!(hit.region_index, 0);
        // 点在柱子圆内优先小环
        let hit2 = nearest_closed_region(&doc, 1200.0, 1200.0, 100.0).expect("hit2");
        assert_eq!(hit2.layer, "COLUMN");
        // 远处无环
        assert!(nearest_closed_region(&doc, 50000.0, 50000.0, 100.0).is_none());
    }

    #[test]
    fn old_json_backfills_region_geometry() {
        // 模拟旧版 .gcsp：闭合环无 center/bounds、文档无 view_bounds
        let mut doc = build_demo_drawing();
        for stat in doc.layers.values_mut() {
            for r in stat.closed_regions.iter_mut() { r.center = (0.0, 0.0); r.bounds = (0.0, 0.0, 0.0, 0.0); }
        }
        doc.view_bounds = None;
        let json = doc.to_json().unwrap();
        let restored = CadDocument::from_json(&json).unwrap();
        assert!(restored.view_bounds.is_some());
        let refs = closed_region_refs(&restored);
        assert!(refs.iter().all(|r| (r.bounds.2 - r.bounds.0) > 0.0), "{refs:?}");
    }

    #[test]
    fn render_badges_and_focus_and_inverse() {
        let doc = build_demo_drawing();
        let out = std::env::temp_dir().join("gcsp_render_test.png");
        let opts = CadRenderOptions {
            zoom: 1.0, show_region_badges: true,
            focus_bounds: Some(pad_bounds((0.0, 0.0, 5400.0, 4200.0), 0.25, 1000.0)),
            selected_region: Some(("ROOM".into(), 0)),
            ..Default::default()
        };
        render_cad_preview_png_ex(&doc, &out, 960, 600, &opts).unwrap();
        assert!(std::fs::metadata(&out).unwrap().len() > 1000);
        // 画布中心应反算回 focus 中心附近
        let (wx, wy) = screen_to_world(&doc, 960, 600, &opts, 480.0, 300.0);
        assert!((wx - 2700.0).abs() < 1.0 && (wy - 2100.0).abs() < 1.0, "{wx},{wy}");
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn classify_categories() {
        use ComponentCategory::*;
        assert_eq!(classify_layer_category("A-WALL"), Wall);
        assert_eq!(classify_layer_category("墙体"), Wall);
        assert_eq!(classify_layer_category("S-COLUMN"), Column);
        assert_eq!(classify_layer_category("KZ1"), Column);
        assert_eq!(classify_layer_category("构造柱"), Column);
        assert_eq!(classify_layer_category("KL-2"), Beam);
        assert_eq!(classify_layer_category("梁"), Beam);
        assert_eq!(classify_layer_category("MC"), DoorWindow);
        assert_eq!(classify_layer_category("门窗"), DoorWindow);
        assert_eq!(classify_layer_category("AXIS"), Axis);
        assert_eq!(classify_layer_category("轴线"), Axis);
        assert_eq!(classify_layer_category("墙标注"), Annotation); // 标注优先于墙
        assert_eq!(classify_layer_category("DIM-尺寸"), Annotation);
        assert_eq!(classify_layer_category("ROOM"), Other);
        assert_eq!(classify_layer_category("SKETCH"), Other); // 短代码不误伤
    }

    #[test]
    fn category_filter_and_fast_render() {
        let doc = build_demo_drawing();
        let out = std::env::temp_dir().join("gcsp_render_filter_test.png");
        let opts = CadRenderOptions {
            zoom: 1.0, show_region_badges: true,
            category_filter: Some(ComponentCategory::Column), fast_preview: true,
            ..Default::default()
        };
        render_cad_preview_png_ex(&doc, &out, 960, 600, &opts).unwrap();
        assert!(std::fs::metadata(&out).unwrap().len() > 1000);
        // 闭合环带类别：COLUMN 环应为柱子
        let refs = closed_region_refs(&doc);
        assert!(refs.iter().filter(|r| r.layer == "COLUMN")
            .all(|r| r.category == ComponentCategory::Column));
    }

    #[test]
    fn builtin_dwg_roundtrip() {
        // 用 acadrust 自造一个 DWG（一条线），验证内置转换 DWG->DXF->现有解析全链路
        let mut doc = acadrust::CadDocument::new();
        let line = acadrust::Line::from_coords(0.0, 0.0, 0.0, 3000.0, 4000.0, 0.0);
        doc.add_entity(acadrust::EntityType::Line(line)).unwrap();
        let dwg = std::env::temp_dir().join("gcsp_roundtrip_test.dwg");
        acadrust::DwgWriter::write_to_file(&dwg, &doc).unwrap();
        let (dxf, note) = convert_dwg_to_temp_dxf(&dwg).expect("builtin convert should succeed");
        assert!(note.contains("内置"), "{note}");
        let cad = load_cad_file(&dwg).expect("load dwg via builtin");
        assert!(!cad.primitives.is_empty(), "primitives empty");
        let _ = std::fs::remove_file(&dwg);
        let _ = std::fs::remove_file(&dxf);
    }

    #[test]
    fn category_summaries_demo() {
        let doc = build_demo_drawing();
        let sums = category_summaries(&doc, 0.001);
        let wall = sums.iter().find(|c| c.category == ComponentCategory::Wall).unwrap();
        assert!((wall.total_length_m - 30.6).abs() < 1e-6);
        let col = sums.iter().find(|c| c.category == ComponentCategory::Column).unwrap();
        assert_eq!(col.region_count, 2);
        assert!((col.closed_area_m2 - 0.392699).abs() < 1e-4, "{}", col.closed_area_m2);
        let door = sums.iter().find(|c| c.category == ComponentCategory::DoorWindow).unwrap();
        assert_eq!(door.block_count, 2);
        // NOTE 标注层不参与
        assert!(sums.iter().all(|c| c.category != ComponentCategory::Annotation));
    }
}

#[cfg(test)]
mod bulge_tests {
    use super::*;
    use std::f64::consts::PI;

    const SQ: [(f64, f64); 4] = [(0.0, 0.0), (2.0, 0.0), (2.0, 2.0), (0.0, 2.0)];
    fn close(a: f64, b: f64) -> bool { (a - b).abs() < 1e-9 }

    #[test]
    fn outward_and_inward_semicircle() {
        let (p, a) = calc_poly_metrics(&SQ, &[0.0, 1.0, 0.0, 0.0], true);
        assert!(close(p, 6.0 + PI) && close(a, 4.0 + PI / 2.0), "{p} {a}");
        let (p, a) = calc_poly_metrics(&SQ, &[0.0, -1.0, 0.0, 0.0], true);
        assert!(close(p, 6.0 + PI) && close(a, 4.0 - PI / 2.0), "{p} {a}");
    }

    #[test]
    fn clockwise_ring_gives_same_area() {
        let cw = [(0.0, 0.0), (0.0, 2.0), (2.0, 2.0), (2.0, 0.0)];
        // 右边仍向外鼓：顺时针走向时凸度为负
        let (_, a) = calc_poly_metrics(&cw, &[0.0, 0.0, -1.0, 0.0], true);
        assert!(close(a, 4.0 + PI / 2.0), "{a}");
    }

    #[test]
    fn two_vertex_circle_closing_bulge_and_open_path() {
        let (p, a) = calc_poly_metrics(&[(0.0, 0.0), (2.0, 0.0)], &[1.0, 1.0], true);
        assert!(close(p, 2.0 * PI) && close(a, PI), "{p} {a}");
        let (p, a) = calc_poly_metrics(&[(0.0, 0.0), (2.0, 0.0)], &[1.0, 1.0], false);
        assert!(close(p, PI) && close(a, 0.0), "{p} {a}");
    }

    #[test]
    fn tessellation_matches_exact_geometry() {
        for b in [1.0, -1.0, 0.4142135623730951, 2.0] {
            let bulges = [0.0, b, 0.0, 0.0];
            let path = tessellate(&SQ, &bulges, true);
            let (p0, a0) = calc_poly_metrics(&SQ, &bulges, true);
            let (p1, a1) = calc_poly_metrics(&path, &[], true);
            assert!((p0 - p1).abs() / p0 < 1e-3 && (a0 - a1).abs() / a0 < 1e-3, "b={b}: {a0} {a1}");
        }
    }

    #[test]
    fn dxf_import_keeps_arcs() {
        let mut d = Drawing::new();
        d.header.version = dxf::enums::AcadVersion::R2013;
        let mut poly = dxf::entities::LwPolyline::default();
        poly.vertices = [(0.0, 0.0, 0.0), (2000.0, 0.0, 1.0), (2000.0, 2000.0, 0.0), (0.0, 2000.0, 0.0)]
            .iter().map(|&(x, y, bulge)| dxf::LwPolylineVertex { x, y, bulge, ..Default::default() }).collect();
        poly.set_is_closed(true);
        d.add_entity(dxf::entities::Entity::new(EntityType::LwPolyline(poly)));
        let path = std::env::temp_dir().join("gcsp_bulge_test.dxf");
        d.save_file(&path).unwrap();
        let doc = load_cad_file(&path).unwrap();
        let reg = &doc.layers.values().find(|l| !l.closed_regions.is_empty()).unwrap().closed_regions[0];
        assert!((reg.area_raw - (4.0e6 + PI * 1.0e6 / 2.0)).abs() < 1e-3, "{}", reg.area_raw);
        assert!((reg.bounds.2 - 3000.0).abs() < 1.0, "{:?}", reg.bounds);
        let back = CadDocument::from_json(&doc.to_json().unwrap()).unwrap();
        assert!(matches!(&back.primitives[0], CadPrimitive::Polyline { bulges, .. } if bulges[1] == 1.0));
        let _ = std::fs::remove_file(&path);
    }
}

//! 多计算表（beta.8）：一个工程含多张计算表（[`CalcSheet`]），可按
//! 文件夹（[`CalcFolder`]）组织；计算行以 `CalcRow.sheet_id` 归属
//! 某张表。旧工程文件无 sheets/sheet_id：[`ProjectDoc::ensure_sheets`]
//! 建「计算表1」（id [`DEFAULT_SHEET_ID`]）并把全部行归入，量不变。
//!
//! 归属口径（单一事实源，evaluate/summarize/check 共用）：
//! - 行 `sheet_id` 为空 = 新行/旧行未归属，归当前表
//!   （`active_sheet_id`）；构造器一律填空串，app 新增行后调用
//!   `ensure_sheets` 即落到当前表，无需逐行赋值。
//! - 行 `sheet_id` 为未知 id（表已删/文件损坏）归第一张表，
//!   不丢行、不静默新建表。
//! - `active_sheet_id` 为空/未知时当前表为第一张表（无表时为
//!   [`DEFAULT_SHEET_ID`]）。
//! 未调用 `ensure_sheets` 的 doc 按同一口径取 effective id 分组
//! （[`ProjectDoc::effective_sheet_id`]），求值/汇总结果与 ensure
//! 后一致；ensure 只是把归属写回行与 active 字段。
//!
//! 变量作用域按表独立（见 [`crate::evaluate_tree`]）：内置常量、
//! 工程参数、图纸量测每表可用；行变量（var_name/R 标签）只在本表
//! 内引用，跨表引用明确报错（一期不支持）。

use crate::{CalcRow, ProjectDoc, RowKind, builtin_constants};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// 默认（第一张）计算表 id：旧文件迁移与新建工程的第一张表。
pub const DEFAULT_SHEET_ID: &str = "sheet-1";

/// 一张计算表。`folder_id` 为空 = 未入文件夹（顶层）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct CalcSheet {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub folder_id: String,
}

/// 计算表文件夹（组织表与子文件夹，不直接含行）。
/// beta.9 可嵌套：`parent_id` 为空 = 顶层（旧文件无此字段
/// serde default 空串，全部顶层，量不变）；同级顺序即
/// `folders`/`sheets` Vec 相对序，随工程文件持久化，
/// 上移/下移只与同级相邻项在 Vec 中交换位置。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct CalcFolder {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    /// 父文件夹 id，空 = 顶层（beta.9 嵌套）
    #[serde(default)]
    pub parent_id: String,
}

/// 在已有 id 集合中分配 `prefix-N` 新 id：N 取已有同前缀数字
/// 后缀最大值 +1（删中间表后不复用其 id；删最高编号表后新表
/// 可能复用该号，规格只要求不冲突），
/// 无数字后缀时从 1 起；仍冲突则继续递增。
fn next_id(prefix: &str, taken: &HashSet<String>) -> String {
    let mut n = taken
        .iter()
        .filter_map(|id| id.strip_prefix(prefix)?.parse::<usize>().ok())
        .max()
        .map(|m| m + 1)
        .unwrap_or(1);
    loop {
        let cand = format!("{prefix}{n}");
        if !taken.contains(&cand) {
            return cand;
        }
        n += 1;
    }
}

/// 重写公式/系数中对旧变量名的标识符引用为新名（复制整表改名用）。
/// 只替换完整标识符（与 formula 分词同口径：字母/下划线/非 ASCII
/// 非保留标点起头，后接字母数字），注释括号 `[...]`/`【...】`/
/// `{...}` 内文本不替换（注释不是引用），函数调用名（标识符后跟
/// `(`）不替换。`V墙` 的改名不会误伤 `V墙2`。
fn rewrite_var_refs(text: &str, rename: &HashMap<String, String>) -> String {
    if rename.is_empty() || text.is_empty() {
        return text.to_string();
    }
    fn is_ident_start(c: char) -> bool {
        c.is_alphabetic()
            || c == '_'
            || (!c.is_ascii()
                && !matches!(
                    c,
                    '（' | '）' | '×' | '÷' | '＋' | '－' | '，' | '．' | '【' | '】'
                ))
    }
    fn is_ident_continue(c: char) -> bool {
        is_ident_start(c) || c.is_ascii_digit()
    }
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        // 注释括号整段原样保留
        let comment_end = match ch {
            '[' => Some(']'),
            '【' => Some('】'),
            '{' => Some('}'),
            _ => None,
        };
        if let Some(end) = comment_end {
            out.push(ch);
            i += 1;
            while i < chars.len() {
                out.push(chars[i]);
                let closed = chars[i] == end;
                i += 1;
                if closed {
                    break;
                }
            }
            continue;
        }
        if is_ident_start(ch) {
            let start = i;
            i += 1;
            while i < chars.len() && is_ident_continue(chars[i]) {
                i += 1;
            }
            let ident: String = chars[start..i].iter().collect();
            // 函数调用名不是变量引用
            let is_call = chars[i..]
                .iter()
                .find(|c| !c.is_whitespace())
                .is_some_and(|&c| c == '(' || c == '（');
            match rename.get(&ident) {
                Some(new) if !is_call => out.push_str(new),
                _ => out.push_str(&ident),
            }
            continue;
        }
        out.push(ch);
        i += 1;
    }
    out
}

impl ProjectDoc {
    /// 第一张表的 id；无表（旧文件未 ensure）时为 [`DEFAULT_SHEET_ID`]。
    pub fn first_sheet_id(&self) -> String {
        self.sheets
            .first()
            .map(|s| s.id.clone())
            .unwrap_or_else(|| DEFAULT_SHEET_ID.to_string())
    }

    /// 当前表的 effective id：active 有效时取 active，否则第一张表。
    /// 不改 doc；[`Self::ensure_sheets`] 会把结果写回 active 字段。
    pub fn effective_active_sheet_id(&self) -> String {
        let active = self.active_sheet_id.trim();
        if !active.is_empty() && self.sheets.iter().any(|s| s.id == active) {
            active.to_string()
        } else {
            self.first_sheet_id()
        }
    }

    /// 一行的 effective 归属表 id（未 ensure 也成立，口径见模块头）：
    /// 空 → 当前表；已知 id → 该表；未知 id → 第一张表。
    pub fn effective_sheet_id(&self, row: &CalcRow) -> String {
        let sid = row.sheet_id.trim();
        if sid.is_empty() {
            self.effective_active_sheet_id()
        } else if self.sheets.iter().any(|s| s.id == sid) {
            sid.to_string()
        } else {
            self.first_sheet_id()
        }
    }

    /// 全部行 effective 归属表 id，与 rows 同序同长（evaluate/check/
    /// summarize 分组用，避免逐行重复扫 sheets）。
    pub(crate) fn effective_sheet_ids(&self) -> Vec<String> {
        let known: HashSet<&str> = self.sheets.iter().map(|s| s.id.as_str()).collect();
        let first = self.first_sheet_id();
        let active = self.effective_active_sheet_id();
        self.rows
            .iter()
            .map(|row| {
                let sid = row.sheet_id.trim();
                if sid.is_empty() {
                    active.clone()
                } else if known.contains(sid) {
                    sid.to_string()
                } else {
                    first.clone()
                }
            })
            .collect()
    }

    /// 表名：按 id 精确匹配，未知 id 返回空串（调用方自行回退展示）。
    pub fn sheet_name(&self, id: &str) -> &str {
        self.sheets
            .iter()
            .find(|s| s.id == id.trim())
            .map(|s| s.name.as_str())
            .unwrap_or("")
    }

    /// 文件夹名：按 id 精确匹配，未知 id 返回空串。
    pub fn folder_name(&self, id: &str) -> &str {
        self.folders
            .iter()
            .find(|f| f.id == id.trim())
            .map(|f| f.name.as_str())
            .unwrap_or("")
    }

    /// 规范化多表结构（幂等，加载旧文件/app 新增行后调用）：
    /// - sheets 为空建「计算表1」（id [`DEFAULT_SHEET_ID`]）；
    ///   表/文件夹 id 为空或重复时补新 id/保留首个（文件损坏兜底，
    ///   不丢表不丢行）；
    /// - 表的 folder_id 未知时清空（回顶层）；
    /// - 先规范 active（空/未知 → 第一张表），再归行：
    ///   sheet_id 空 → 当前表，未知 id → 第一张表。
    pub fn ensure_sheets(&mut self) {
        // 文件夹 id 规范化：空 id 补 folder-N，重复 id 保留首个
        let mut folder_ids: HashSet<String> = HashSet::new();
        let mut folders: Vec<CalcFolder> = Vec::with_capacity(self.folders.len());
        for mut f in std::mem::take(&mut self.folders) {
            f.id = f.id.trim().to_string();
            if f.id.is_empty() {
                f.id = next_id("folder-", &folder_ids);
            }
            if folder_ids.insert(f.id.clone()) {
                folders.push(f);
            }
        }
        // beta.9 父文件夹规范化：未知/指向自身清回顶层；
        // 文件损坏成环时逐个断环（清当前节点 parent），
        // 保证树渲染 DFS 必终止、不丢文件夹
        for f in &mut folders {
            f.parent_id = f.parent_id.trim().to_string();
            if f.parent_id == f.id || !folder_ids.contains(&f.parent_id) {
                f.parent_id.clear();
            }
        }
        for i in 0..folders.len() {
            let mut seen: HashSet<String> = HashSet::new();
            let mut cur = folders[i].id.clone();
            loop {
                if !seen.insert(cur.clone()) {
                    folders[i].parent_id.clear();
                    break;
                }
                let parent = folders
                    .iter()
                    .find(|f| f.id == cur)
                    .map(|f| f.parent_id.clone())
                    .unwrap_or_default();
                if parent.is_empty() {
                    break;
                }
                cur = parent;
            }
        }
        self.folders = folders;

        if self.sheets.is_empty() {
            self.sheets.push(CalcSheet {
                id: DEFAULT_SHEET_ID.to_string(),
                name: "计算表1".to_string(),
                folder_id: String::new(),
            });
        }
        let mut sheet_ids: HashSet<String> = HashSet::new();
        let mut sheets: Vec<CalcSheet> = Vec::with_capacity(self.sheets.len());
        for mut s in std::mem::take(&mut self.sheets) {
            s.id = s.id.trim().to_string();
            if s.id.is_empty() {
                s.id = next_id("sheet-", &sheet_ids);
            }
            if !sheet_ids.insert(s.id.clone()) {
                continue; // 重复 id 保留首个，其行归首个同 id 表
            }
            s.folder_id = s.folder_id.trim().to_string();
            if !s.folder_id.is_empty() && !folder_ids.contains(&s.folder_id) {
                s.folder_id.clear();
            }
            sheets.push(s);
        }
        self.sheets = sheets;

        // 先规范 active，再按 active 归空 sheet_id 的行
        self.active_sheet_id = self.effective_active_sheet_id();
        let first = self.first_sheet_id();
        let active = self.active_sheet_id.clone();
        for row in &mut self.rows {
            let sid = row.sheet_id.trim();
            row.sheet_id = if sid.is_empty() {
                active.clone()
            } else if sheet_ids.contains(sid) {
                sid.to_string()
            } else {
                first.clone()
            };
        }
    }

    /// 新增计算表，返回新表 id（`sheet-N` 与现有表不冲突）。
    /// name 为空时自动命名「计算表N」（N 为新 id 数字后缀）；
    /// folder_id 未知时按顶层处理。不切换当前表。
    pub fn add_sheet(&mut self, name: &str, folder_id: &str) -> String {
        self.ensure_sheets();
        let taken: HashSet<String> = self.sheets.iter().map(|s| s.id.clone()).collect();
        let id = next_id("sheet-", &taken);
        let name = if name.trim().is_empty() {
            let n = id.strip_prefix("sheet-").unwrap_or("");
            format!("计算表{n}")
        } else {
            name.trim().to_string()
        };
        let folder_id = folder_id.trim();
        let folder_id = if self.folders.iter().any(|f| f.id == folder_id) {
            folder_id.to_string()
        } else {
            String::new()
        };
        self.sheets.push(CalcSheet {
            id: id.clone(),
            name,
            folder_id,
        });
        id
    }

    /// 新增顶层文件夹，返回新文件夹 id（见 [`Self::add_folder_in`]）。
    pub fn add_folder(&mut self, name: &str) -> String {
        self.add_folder_in(name, "")
    }

    /// 新增文件夹（beta.9 可嵌套）：parent_id 为父文件夹，
    /// 空/未知按顶层。返回新 id（`folder-N` 不冲突）；
    /// name 为空自动命名「文件夹N」。新文件夹排同级末尾。
    pub fn add_folder_in(&mut self, name: &str, parent_id: &str) -> String {
        self.ensure_sheets();
        let taken: HashSet<String> = self.folders.iter().map(|f| f.id.clone()).collect();
        let id = next_id("folder-", &taken);
        let name = if name.trim().is_empty() {
            let n = id.strip_prefix("folder-").unwrap_or("");
            format!("文件夹{n}")
        } else {
            name.trim().to_string()
        };
        let parent_id = parent_id.trim();
        let parent_id = if self.folders.iter().any(|f| f.id == parent_id) {
            parent_id.to_string()
        } else {
            String::new()
        };
        self.folders.push(CalcFolder {
            id: id.clone(),
            name,
            parent_id,
        });
        id
    }

    /// 某文件夹的全部后代文件夹 id（不含自身，DFS 序；
    /// 防环移入判定用，ensure 后无环必终止）。
    pub fn folder_descendant_ids(&self, id: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut stack: Vec<String> = vec![id.trim().to_string()];
        while let Some(cur) = stack.pop() {
            for f in self.folders.iter().filter(|f| f.parent_id == cur) {
                if !out.contains(&f.id) {
                    out.push(f.id.clone());
                    stack.push(f.id.clone());
                }
            }
        }
        out
    }

    /// 把文件夹移入另一文件夹（parent_id 空 = 移回顶层）。
    /// 防环：目标为自身或自身后代时拒绝（false 不改动）；
    /// id/目标未知同样 false。
    pub fn move_folder_to_parent(&mut self, id: &str, parent_id: &str) -> bool {
        self.ensure_sheets();
        let id = id.trim();
        let parent_id = parent_id.trim();
        if !self.folders.iter().any(|f| f.id == id) {
            return false;
        }
        if !parent_id.is_empty() {
            if parent_id == id || !self.folders.iter().any(|f| f.id == parent_id) {
                return false;
            }
            if self
                .folder_descendant_ids(id)
                .iter()
                .any(|d| d == parent_id)
            {
                return false; // 移入自身子级成环，拒绝
            }
        }
        match self.folders.iter_mut().find(|f| f.id == id) {
            Some(f) => {
                f.parent_id = parent_id.to_string();
                true
            }
            None => false,
        }
    }

    /// 同级上移/下移计算表（delta -1/+1）：与同文件夹内
    /// 相邻表在 sheets Vec 中交换相对序（持久化即 Vec 序）。
    /// 已在同级首/尾或 id 未知返回 false 不改动。
    pub fn move_sheet_sibling(&mut self, id: &str, delta: i32) -> bool {
        self.ensure_sheets();
        let Some(pos) = self.sheets.iter().position(|s| s.id == id.trim()) else {
            return false;
        };
        let folder = self.sheets[pos].folder_id.clone();
        let siblings: Vec<usize> = self
            .sheets
            .iter()
            .enumerate()
            .filter(|(_, s)| s.folder_id == folder)
            .map(|(i, _)| i)
            .collect();
        let Some(k) = siblings.iter().position(|&i| i == pos) else {
            return false;
        };
        let target = k as i32 + delta.signum();
        if delta == 0 || target < 0 || target as usize >= siblings.len() {
            return false;
        }
        self.sheets.swap(pos, siblings[target as usize]);
        true
    }

    /// 同级上移/下移文件夹（delta -1/+1）：与同父级相邻
    /// 文件夹交换相对序。已在首/尾或 id 未知 false。
    pub fn move_folder_sibling(&mut self, id: &str, delta: i32) -> bool {
        self.ensure_sheets();
        let Some(pos) = self.folders.iter().position(|f| f.id == id.trim()) else {
            return false;
        };
        let parent = self.folders[pos].parent_id.clone();
        let siblings: Vec<usize> = self
            .folders
            .iter()
            .enumerate()
            .filter(|(_, f)| f.parent_id == parent)
            .map(|(i, _)| i)
            .collect();
        let Some(k) = siblings.iter().position(|&i| i == pos) else {
            return false;
        };
        let target = k as i32 + delta.signum();
        if delta == 0 || target < 0 || target as usize >= siblings.len() {
            return false;
        }
        self.folders.swap(pos, siblings[target as usize]);
        true
    }

    /// 某父级下子文件夹（parent_id 空 = 顶层），同级 Vec 序。
    pub fn child_folders(&self, parent_id: &str) -> Vec<&CalcFolder> {
        self.folders
            .iter()
            .filter(|f| f.parent_id == parent_id.trim())
            .collect()
    }

    /// 某文件夹下计算表（folder_id 空 = 顶层表），同级 Vec 序。
    pub fn sheets_in_folder(&self, folder_id: &str) -> Vec<&CalcSheet> {
        self.sheets
            .iter()
            .filter(|s| s.folder_id == folder_id.trim())
            .collect()
    }

    /// 重命名计算表；id 未知或新名为空返回 false 不改动。
    pub fn rename_sheet(&mut self, id: &str, name: &str) -> bool {
        self.ensure_sheets();
        if name.trim().is_empty() {
            return false;
        }
        match self.sheets.iter_mut().find(|s| s.id == id.trim()) {
            Some(s) => {
                s.name = name.trim().to_string();
                true
            }
            None => false,
        }
    }

    /// 重命名文件夹；id 未知或新名为空返回 false 不改动。
    pub fn rename_folder(&mut self, id: &str, name: &str) -> bool {
        self.ensure_sheets();
        if name.trim().is_empty() {
            return false;
        }
        match self.folders.iter_mut().find(|f| f.id == id.trim()) {
            Some(f) => {
                f.name = name.trim().to_string();
                true
            }
            None => false,
        }
    }

    /// 复制整表：新表名「原名 副本」、同文件夹，拷贝行深拷贝追加到
    /// rows 末尾（相对序不变，sheet_id 设新表 id）。拷贝行非空
    /// var_name 改全工程唯一名（原名_2、_3…避开已有变量/参数/
    /// 量测/内置常量），拷贝行 formula/count_expr 中对旧变量的
    /// 标识符引用同步重写（注释文本不改；R 标签按表独立且拷贝
    /// 相对序不变，原样保留即指向拷贝行）。不切换当前表。
    /// id 未知返回 None。
    pub fn duplicate_sheet(&mut self, id: &str) -> Option<String> {
        self.ensure_sheets();
        let src = self.sheets.iter().find(|s| s.id == id.trim())?.clone();
        let taken: HashSet<String> = self.sheets.iter().map(|s| s.id.clone()).collect();
        let new_id = next_id("sheet-", &taken);
        self.sheets.push(CalcSheet {
            id: new_id.clone(),
            name: format!("{} 副本", src.name),
            folder_id: src.folder_id.clone(),
        });

        // 变量改名表：旧名 -> 全工程唯一新名（同名多行共用一映射，
        // 保持源表引用语义；源表内重复定义仍按重复报错）
        let mut used: HashSet<String> = self
            .rows
            .iter()
            .map(|r| r.var_name.trim().to_string())
            .filter(|v| !v.is_empty())
            .collect();
        used.extend(
            self.parameters
                .iter()
                .map(|p| p.name.trim().to_string())
                .filter(|v| !v.is_empty()),
        );
        used.extend(self.measurements.iter().map(|m| m.id.clone()));
        used.extend(builtin_constants().iter().map(|(k, _, _)| k.to_string()));
        let mut rename: HashMap<String, String> = HashMap::new();
        for row in self.rows.iter().filter(|r| r.sheet_id == src.id) {
            let old = row.var_name.trim();
            if old.is_empty() || rename.contains_key(old) {
                continue;
            }
            let mut n = 2usize;
            let new = loop {
                let cand = format!("{old}_{n}");
                if !used.contains(&cand) {
                    break cand;
                }
                n += 1;
            };
            used.insert(new.clone());
            rename.insert(old.to_string(), new);
        }

        let mut copies: Vec<CalcRow> = self
            .rows
            .iter()
            .filter(|r| r.sheet_id == src.id)
            .cloned()
            .collect();
        for row in &mut copies {
            row.sheet_id = new_id.clone();
            let old = row.var_name.trim().to_string();
            if let Some(new) = rename.get(&old) {
                row.var_name = new.clone();
            }
            row.formula = rewrite_var_refs(&row.formula, &rename);
            row.count_expr = rewrite_var_refs(&row.count_expr, &rename);
        }
        self.rows.extend(copies);
        Some(new_id)
    }

    /// 删除计算表及其全部行；最后一张表拒绝（false 不改动），
    /// id 未知 false。删的是当前表时 active 切到同位置的相邻表
    /// （无则最后一张）。
    pub fn delete_sheet(&mut self, id: &str) -> bool {
        self.ensure_sheets();
        if self.sheets.len() <= 1 {
            return false;
        }
        let Some(pos) = self.sheets.iter().position(|s| s.id == id.trim()) else {
            return false;
        };
        let removed = self.sheets.remove(pos);
        self.rows.retain(|r| r.sheet_id != removed.id);
        if self.active_sheet_id == removed.id {
            let next = pos.min(self.sheets.len() - 1);
            self.active_sheet_id = self.sheets[next].id.clone();
        }
        true
    }

    /// 删除文件夹；其中计算表与子文件夹上移一层到被删
    /// 文件夹的父级（顶层文件夹则回顶层），表/行/子级
    /// 一律不丢。id 未知返回 false。
    pub fn delete_folder(&mut self, id: &str) -> bool {
        self.ensure_sheets();
        let id = id.trim().to_string();
        let Some(parent) = self
            .folders
            .iter()
            .find(|f| f.id == id)
            .map(|f| f.parent_id.clone())
        else {
            return false;
        };
        self.folders.retain(|f| f.id != id);
        for f in &mut self.folders {
            if f.parent_id == id {
                f.parent_id = parent.clone();
            }
        }
        for s in &mut self.sheets {
            if s.folder_id == id {
                s.folder_id = parent.clone();
            }
        }
        true
    }

    /// 把计算表移入文件夹（folder_id 空 = 移回顶层）；
    /// 表 id 未知或 folder_id 非空但未知时返回 false 不改动。
    pub fn move_sheet_to_folder(&mut self, id: &str, folder_id: &str) -> bool {
        self.ensure_sheets();
        let folder_id = folder_id.trim();
        if !folder_id.is_empty() && !self.folders.iter().any(|f| f.id == folder_id) {
            return false;
        }
        match self.sheets.iter_mut().find(|s| s.id == id.trim()) {
            Some(s) => {
                s.folder_id = folder_id.to_string();
                true
            }
            None => false,
        }
    }

    /// 某表行下标（effective 归属，doc.rows 0-based，行序）；
    /// sheet_id 空按当前表，未知 id 返回空。
    pub fn sheet_row_indices(&self, sheet_id: &str) -> Vec<usize> {
        let want = if sheet_id.trim().is_empty() {
            self.effective_active_sheet_id()
        } else {
            sheet_id.trim().to_string()
        };
        self.effective_sheet_ids()
            .iter()
            .enumerate()
            .filter(|(_, sid)| **sid == want)
            .map(|(i, _)| i)
            .collect()
    }

    /// 某表明细行数（effective 归属；分组行不计）。
    pub fn sheet_item_count(&self, sheet_id: &str) -> usize {
        let want = if sheet_id.trim().is_empty() {
            self.effective_active_sheet_id()
        } else {
            sheet_id.trim().to_string()
        };
        self.effective_sheet_ids()
            .iter()
            .zip(self.rows.iter())
            .filter(|(sid, row)| **sid == want && row.kind == RowKind::Item)
            .count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Specialty, SummaryDimension, evaluate_tree, summarize, summarize_by_specialty,
        summarize_sheet,
    };

    fn item(var: &str, name: &str, formula: &str, unit: &str) -> CalcRow {
        CalcRow::item(1, Specialty::Civil, var, name, formula, "1", unit, "")
    }

    /// 两表 doc：表1 砌体 10+引用行 5；表2 地面 20+不计行 7。
    fn two_sheet_doc() -> ProjectDoc {
        let mut doc = ProjectDoc {
            rows: vec![
                CalcRow::group(0, Specialty::Civil, "砌体工程"),
                item("V墙", "砌体墙", "10", "m³"),
                item("", "引用墙", "V墙*0.5", "m³"),
            ],
            sheets: Vec::new(),
            folders: Vec::new(),
            active_sheet_id: String::new(),
            ..Default::default()
        };
        doc.ensure_sheets();
        let s2 = doc.add_sheet("装修表", "");
        let mut excluded = item("", "备选地面", "7", "m²");
        excluded.exclude_from_total = true;
        excluded.sheet_id = s2.clone();
        let mut group2 = CalcRow::group(0, Specialty::Decoration, "地面工程");
        group2.sheet_id = s2.clone();
        let mut floor = item("S地面", "客厅地面", "20", "m²");
        floor.sheet_id = s2;
        doc.rows.extend([group2, floor, excluded]);
        doc
    }

    #[test]
    fn old_json_without_sheets_quantity_unchanged() {
        // beta.8 前旧文件：无 sheets/folders/active、行无 sheet_id
        let old = r#"{
            "schema_version": 2, "project_name": "旧工程",
            "expr_decimals": 4, "total_decimals": 3,
            "rows": [
                {"kind":"Group","level":0,"collapsed":false,"specialty":"Civil","var_name":"","name":"砌体","formula":"","unit":"","note":""},
                {"kind":"Item","level":1,"collapsed":false,"specialty":"Civil","var_name":"V墙","name":"墙","formula":"10*0.24","unit":"m³","note":""},
                {"kind":"Item","level":1,"collapsed":false,"specialty":"Civil","var_name":"","name":"引用","formula":"V墙*2","unit":"m³","note":""}
            ]
        }"#;
        let doc = ProjectDoc::from_json_str(old).expect("旧文件应可加载");
        assert_eq!(doc.sheets.len(), 1);
        assert_eq!(doc.sheets[0].id, DEFAULT_SHEET_ID);
        assert_eq!(doc.sheets[0].name, "计算表1");
        assert_eq!(doc.active_sheet_id, DEFAULT_SHEET_ID);
        assert!(doc.rows.iter().all(|r| r.sheet_id == DEFAULT_SHEET_ID));
        let evals = evaluate_tree(&doc);
        assert_eq!(evals[1].subtotal, Ok(2.4));
        assert_eq!(evals[2].subtotal, Ok(4.8), "同表引用量不变");
        assert!((evals[0].group_totals["m³"] - 7.2).abs() < 1e-9);
        let codes: Vec<&str> = evals.iter().map(|e| e.tree_code.as_str()).collect();
        assert_eq!(codes, ["1", "1.1", "1.2"]);
        assert_eq!(evals[1].seq_label, "R1");
        assert_eq!(evals[2].seq_label, "R2");
        // 未 ensure 的旧形态 doc（构造器行 sheet_id 空、无表）求值一致
        let raw = ProjectDoc {
            rows: vec![
                CalcRow::group(0, Specialty::Civil, "砌体"),
                item("V墙", "墙", "10*0.24", "m³"),
                item("", "引用", "V墙*2", "m³"),
            ],
            sheets: Vec::new(),
            folders: Vec::new(),
            active_sheet_id: String::new(),
            ..Default::default()
        };
        assert!(raw.rows.iter().all(|r| r.sheet_id.is_empty()), "构造器填空");
        let evals = evaluate_tree(&raw);
        assert_eq!(evals[2].subtotal, Ok(4.8));
        assert!((evals[0].group_totals["m³"] - 7.2).abs() < 1e-9);
    }

    #[test]
    fn ensure_assigns_empty_to_active_and_unknown_to_first() {
        let mut doc = two_sheet_doc();
        let s2 = doc.sheets[1].id.clone();
        doc.active_sheet_id = s2.clone();
        // 新行（构造器空 sheet_id）归当前表；未知 id 归第一表
        doc.rows.push(item("", "新行", "1", "m³"));
        let mut stray = item("", "野行", "2", "m³");
        stray.sheet_id = "sheet-99".into();
        doc.rows.push(stray);
        doc.ensure_sheets();
        assert_eq!(doc.rows[doc.rows.len() - 2].sheet_id, s2, "空归当前表");
        assert_eq!(
            doc.rows[doc.rows.len() - 1].sheet_id,
            DEFAULT_SHEET_ID,
            "未知归第一表"
        );
        // active 未知 -> 第一表，空行随之归第一表；ensure 幂等
        doc.active_sheet_id = "sheet-99".into();
        doc.rows.push(item("", "又一行", "3", "m³"));
        doc.ensure_sheets();
        assert_eq!(doc.active_sheet_id, DEFAULT_SHEET_ID);
        assert_eq!(doc.rows.last().unwrap().sheet_id, DEFAULT_SHEET_ID);
        let snapshot = doc.clone();
        doc.ensure_sheets();
        assert_eq!(doc, snapshot, "ensure 幂等");
        // 未 ensure 时 effective 分组与 ensure 后一致
        let mut raw = two_sheet_doc();
        raw.active_sheet_id = raw.sheets[1].id.clone();
        raw.rows.push(item("", "新行", "1", "m²"));
        let eff_before = raw.effective_sheet_ids();
        raw.ensure_sheets();
        let eff_after: Vec<String> = raw.rows.iter().map(|r| r.sheet_id.clone()).collect();
        assert_eq!(eff_before, eff_after);
    }

    #[test]
    fn multi_sheet_numbering_seq_collapsed_and_group_totals_independent() {
        // 行交错存放：编号/R 标签/折叠/分组小计仍按表独立
        let mut doc = ProjectDoc {
            rows: Vec::new(),
            sheets: Vec::new(),
            folders: Vec::new(),
            active_sheet_id: String::new(),
            ..Default::default()
        };
        doc.ensure_sheets();
        let s2 = doc.add_sheet("表二", "");
        let mut g1 = CalcRow::group(0, Specialty::Civil, "甲组");
        g1.collapsed = true;
        let a1 = item("V甲", "甲墙", "10", "m³");
        let mut g2 = CalcRow::group(0, Specialty::Civil, "乙组");
        g2.sheet_id = s2.clone();
        let mut b1 = item("V乙", "乙墙", "20", "m³");
        b1.sheet_id = s2.clone();
        let a2 = item("", "甲引用", "V甲+R1", "m³"); // R1 = 本表第一明细
        let mut b2 = item("", "乙引用", "V乙+R1", "m³");
        b2.sheet_id = s2;
        doc.rows = vec![g1, g2, a1, b1, a2, b2];
        doc.ensure_sheets();
        let evals = evaluate_tree(&doc);
        assert_eq!(evals.len(), doc.rows.len(), "outputs 与 rows 同序同长");
        let codes: Vec<&str> = evals.iter().map(|e| e.tree_code.as_str()).collect();
        assert_eq!(codes, ["1", "1", "1.1", "1.1", "1.2", "1.2"], "编号按表");
        assert_eq!(evals[2].seq_label, "R1");
        assert_eq!(evals[3].seq_label, "R1", "R 标签按表独立");
        assert_eq!(evals[4].subtotal, Ok(20.0), "甲表 R1=甲墙 10");
        assert_eq!(evals[5].subtotal, Ok(40.0), "乙表 R1=乙墙 20");
        // 甲组折叠只藏甲表明细，乙表行可见
        assert!(!evals[2].visible && !evals[4].visible);
        assert!(evals[3].visible && evals[5].visible);
        // 分组小计只汇总同表后续行（他表行跳过不终止）
        assert_eq!(evals[0].group_totals["m³"], 30.0);
        assert_eq!(evals[1].group_totals["m³"], 60.0);
    }

    #[test]
    fn summarize_all_sheets_equals_sum_of_sheets_and_excludes() {
        let doc = two_sheet_doc();
        let s2 = doc.sheets[1].id.clone();
        // 全表汇总：m³ 15（表1），m² 20（表2，不计行 7 排除）
        let all = summarize_by_specialty(&doc);
        let total = |entries: &[crate::SummaryEntry], unit: &str| -> f64 {
            entries
                .iter()
                .filter(|e| e.unit == unit)
                .map(|e| e.quantity)
                .sum()
        };
        assert_eq!(total(&all, "m³"), 15.0);
        assert_eq!(total(&all, "m²"), 20.0, "不计行不进全表汇总");
        let sheet1 = summarize_sheet(&doc, DEFAULT_SHEET_ID, SummaryDimension::Specialty);
        let sheet2 = summarize_sheet(&doc, &s2, SummaryDimension::Specialty);
        assert_eq!(total(&sheet1, "m³"), 15.0);
        assert_eq!(total(&sheet1, "m²"), 0.0);
        assert_eq!(total(&sheet2, "m²"), 20.0, "不计行不进按表汇总");
        assert_eq!(
            total(&all, "m³") + total(&all, "m²"),
            total(&sheet1, "m³") + total(&sheet2, "m²"),
            "多表总和=各表和"
        );
        // 未知表 id 空结果；空 id 按当前表（默认表1）
        assert!(summarize_sheet(&doc, "sheet-99", SummaryDimension::Specialty).is_empty());
        assert_eq!(
            total(
                &summarize_sheet(&doc, "", SummaryDimension::Specialty),
                "m³"
            ),
            15.0
        );
        // summarize 全部表计入（楼层维度同样）
        let by_floor = summarize(&doc, SummaryDimension::Floor);
        assert_eq!(total(&by_floor, "m³") + total(&by_floor, "m²"), 35.0);
    }

    #[test]
    fn cross_sheet_reference_errors_and_same_name_vars_independent() {
        let mut doc = two_sheet_doc();
        let s2 = doc.sheets[1].id.clone();
        // 表2 引用表1 的 V墙 -> 跨表明确报错
        let mut cross = item("", "跨表引用", "V墙*2", "m³");
        cross.sheet_id = s2.clone();
        doc.rows.push(cross);
        // 表2 系数引用表1 变量同样报错
        let mut cross_count =
            CalcRow::item(1, Specialty::Civil, "", "系数跨表", "10", "V墙", "m³", "");
        cross_count.sheet_id = s2.clone();
        doc.rows.push(cross_count);
        let evals = evaluate_tree(&doc);
        let cross_err = evals[6].subtotal.clone().unwrap_err();
        assert_eq!(
            cross_err, "跨计算表引用 'V墙'（在「计算表1」），一期不支持，请在本表内引用",
            "跨表报错文案"
        );
        let count_err = evals[7].subtotal.clone().unwrap_err();
        assert!(count_err.contains("跨计算表引用 'V墙'"), "{count_err}");
        // 表2 定义同名 V墙（不同值）不冲突，表2 内引用取本表值；
        // 工程参数/内置常量每表可用
        let mut own = item("V墙", "表二墙", "3", "m³");
        own.sheet_id = s2.clone();
        let mut use_own = item("", "表二引用", "V墙+层高+Φ8", "m³");
        use_own.sheet_id = s2;
        doc.rows.extend([own, use_own]);
        let evals = evaluate_tree(&doc);
        assert_eq!(evals[8].subtotal, Ok(3.0), "同名变量不同表独立");
        // 层高默认参数 3.0、Φ8=0.395：3+3+0.395
        assert_eq!(evals[9].subtotal, Ok(6.395));
        // 表1 原引用不受表2 同名定义影响
        assert_eq!(evals[2].subtotal, Ok(5.0));
    }

    #[test]
    fn forward_reference_same_sheet_still_errors() {
        let doc = ProjectDoc {
            rows: vec![
                item("", "先引用", "V后*2", "m³"),
                item("V后", "后定义", "10", "m³"),
            ],
            sheets: Vec::new(),
            folders: Vec::new(),
            active_sheet_id: String::new(),
            ..Default::default()
        };
        let evals = evaluate_tree(&doc);
        let err = evals[0].subtotal.clone().unwrap_err();
        assert!(err.contains("定义在下方"), "{err}");
        assert_eq!(evals[1].subtotal, Ok(10.0));
    }

    #[test]
    fn duplicate_sheet_renames_vars_rewrites_refs_quantity_equal() {
        let mut doc = ProjectDoc {
            rows: vec![
                CalcRow::group(0, Specialty::Civil, "砌体工程"),
                item("V墙", "砌体墙", "10[V墙毛量]", "m³"),
                item("V墙2", "另一墙", "1", "m³"),
                CalcRow::item(
                    1,
                    Specialty::Civil,
                    "",
                    "引用行",
                    "V墙[引用V墙]*0.5+V墙2",
                    "2",
                    "m³",
                    "",
                ),
                CalcRow::item(1, Specialty::Civil, "", "系数引用", "4", "V墙/10", "m³", ""),
            ],
            sheets: Vec::new(),
            folders: Vec::new(),
            active_sheet_id: String::new(),
            ..Default::default()
        };
        doc.ensure_sheets();
        let folder = doc.add_folder("主体");
        assert!(doc.move_sheet_to_folder(DEFAULT_SHEET_ID, &folder));
        let before_rows = doc.rows.len();
        let copy_id = doc.duplicate_sheet(DEFAULT_SHEET_ID).expect("复制应成功");
        assert_ne!(copy_id, DEFAULT_SHEET_ID);
        assert_eq!(doc.sheet_name(&copy_id), "计算表1 副本");
        assert_eq!(
            doc.sheets
                .iter()
                .find(|s| s.id == copy_id)
                .unwrap()
                .folder_id,
            folder,
            "副本同文件夹"
        );
        assert_eq!(doc.active_sheet_id, DEFAULT_SHEET_ID, "复制不切当前表");
        assert_eq!(doc.rows.len(), before_rows * 2, "拷贝行追加末尾");
        let copies = &doc.rows[before_rows..];
        assert!(copies.iter().all(|r| r.sheet_id == copy_id));
        assert_eq!(copies[1].var_name, "V墙_2");
        assert_eq!(copies[2].var_name, "V墙2_2");
        assert_eq!(copies[1].formula, "10[V墙毛量]", "注释文本不重写");
        assert_eq!(
            copies[3].formula, "V墙_2[引用V墙]*0.5+V墙2_2",
            "标识符引用重写、注释不改、V墙不误伤V墙2"
        );
        assert_eq!(copies[4].count_expr, "V墙_2/10", "系数引用重写");
        // 量相等：原表与副本按表汇总一致，求值无跨表错误
        fn total(doc: &ProjectDoc, sid: &str) -> f64 {
            summarize_sheet(doc, sid, SummaryDimension::Specialty)
                .iter()
                .map(|e| e.quantity)
                .sum()
        }
        assert_eq!(total(&doc, DEFAULT_SHEET_ID), total(&doc, &copy_id));
        assert_eq!(total(&doc, &copy_id), 10.0 + 1.0 + (5.0 + 1.0) * 2.0 + 4.0);
        // 再复制原表：改名避开已有 V墙_2 -> V墙_3
        let copy2 = doc.duplicate_sheet(DEFAULT_SHEET_ID).unwrap();
        let last: Vec<&CalcRow> = doc.rows.iter().filter(|r| r.sheet_id == copy2).collect();
        assert_eq!(last[1].var_name, "V墙_3");
        assert_eq!(total(&doc, &copy2), total(&doc, DEFAULT_SHEET_ID));
        // 未知表复制失败
        assert!(doc.duplicate_sheet("sheet-99").is_none());
    }

    #[test]
    fn delete_sheet_and_last_sheet_refused() {
        let mut doc = two_sheet_doc();
        let s2 = doc.sheets[1].id.clone();
        doc.active_sheet_id = s2.clone();
        assert!(!doc.delete_sheet("sheet-99"), "未知表删除失败");
        assert!(doc.delete_sheet(&s2));
        assert_eq!(doc.sheets.len(), 1);
        assert_eq!(doc.active_sheet_id, DEFAULT_SHEET_ID, "active 调整");
        assert!(doc.rows.iter().all(|r| r.sheet_id == DEFAULT_SHEET_ID));
        assert_eq!(doc.rows.len(), 3, "被删表行一并删除");
        assert!(!doc.delete_sheet(DEFAULT_SHEET_ID), "最后一表拒绝");
        assert_eq!(doc.sheets.len(), 1);
        assert_eq!(doc.rows.len(), 3);
        // 新表 id 与现有不冲突、空名自动命名计算表N
        let s3 = doc.add_sheet("", "");
        assert_eq!(doc.sheets.iter().filter(|s| s.id == s3).count(), 1);
        assert_eq!(
            doc.sheet_name(&s3),
            format!("计算表{}", &s3["sheet-".len()..])
        );
        // 删中间表后新 id 取最大后缀+1，不复用中间号
        let s4 = doc.add_sheet("表四", "");
        assert!(doc.delete_sheet(&s3));
        let s5 = doc.add_sheet("", "");
        assert_ne!(s5, s3);
        assert_ne!(s5, s4);
    }

    #[test]
    fn folders_add_rename_move_delete() {
        let mut doc = two_sheet_doc();
        let s2 = doc.sheets[1].id.clone();
        let f1 = doc.add_folder("主体工程");
        let f2 = doc.add_folder("");
        assert_ne!(f1, f2);
        assert!(!doc.folder_name(&f2).is_empty(), "空名自动命名");
        assert!(doc.rename_folder(&f1, "主体"));
        assert_eq!(doc.folder_name(&f1), "主体");
        assert!(!doc.rename_folder("folder-99", "x"));
        assert!(!doc.rename_folder(&f1, "  "), "空名拒绝");
        assert!(doc.move_sheet_to_folder(&s2, &f1));
        assert_eq!(
            doc.sheets.iter().find(|s| s.id == s2).unwrap().folder_id,
            f1
        );
        assert!(
            !doc.move_sheet_to_folder(&s2, "folder-99"),
            "未知文件夹拒绝"
        );
        assert!(!doc.move_sheet_to_folder("sheet-99", &f1));
        // add_sheet 直接入文件夹；未知文件夹回顶层
        let s3 = doc.add_sheet("表三", &f1);
        assert_eq!(
            doc.sheets.iter().find(|s| s.id == s3).unwrap().folder_id,
            f1
        );
        let s4 = doc.add_sheet("表四", "folder-99");
        assert_eq!(
            doc.sheets.iter().find(|s| s.id == s4).unwrap().folder_id,
            ""
        );
        // 删文件夹：表回顶层、行不动
        let rows_before = doc.rows.len();
        assert!(doc.delete_folder(&f1));
        assert!(doc.sheets.iter().all(|s| s.folder_id != f1));
        assert_eq!(doc.rows.len(), rows_before);
        assert!(!doc.delete_folder(&f1), "重复删失败");
        // 移回顶层
        assert!(doc.move_sheet_to_folder(&s2, &f2));
        assert!(doc.move_sheet_to_folder(&s2, ""));
        assert_eq!(
            doc.sheets.iter().find(|s| s.id == s2).unwrap().folder_id,
            ""
        );
        // 重命名表
        assert!(doc.rename_sheet(&s2, "装修计算表"));
        assert_eq!(doc.sheet_name(&s2), "装修计算表");
        assert!(!doc.rename_sheet(&s2, ""));
        assert!(!doc.rename_sheet("sheet-99", "x"));
        assert_eq!(doc.sheet_name("sheet-99"), "");
    }

    #[test]
    fn sheets_serde_roundtrip() {
        let mut doc = two_sheet_doc();
        let f = doc.add_folder("主体");
        let s2 = doc.sheets[1].id.clone();
        doc.move_sheet_to_folder(&s2, &f);
        doc.active_sheet_id = s2;
        let back = ProjectDoc::from_json_str(&serde_json::to_string(&doc).unwrap()).unwrap();
        assert_eq!(back.sheets, doc.sheets);
        assert_eq!(back.folders, doc.folders);
        assert_eq!(back.active_sheet_id, doc.active_sheet_id);
        assert_eq!(back.rows, doc.rows);
        // CalcSheet 旧 JSON 缺 folder_id 默认空
        let s: CalcSheet = serde_json::from_str(r#"{"id":"sheet-1","name":"计算表1"}"#).unwrap();
        assert_eq!(s.folder_id, "");
    }
    #[test]
    fn nested_folders_cycle_guard_delete_reparent_and_sort() {
        // beta.9 嵌套：项目 > 主体 > 土建 > 表；防环/删上移/排序
        let mut doc = two_sheet_doc();
        let s2 = doc.sheets[1].id.clone();
        let top = doc.add_folder("主体工程");
        let mid = doc.add_folder_in("土建", &top);
        let leaf = doc.add_folder_in("砌体", &mid);
        assert_eq!(doc.child_folders("").len(), 1);
        assert_eq!(doc.child_folders(&top)[0].id, mid);
        assert!(doc.move_sheet_to_folder(&s2, &leaf));
        assert_eq!(doc.sheets_in_folder(&leaf)[0].id, s2);
        // 后代集合与防环：移入自身/子级拒绝且不改动
        let desc = doc.folder_descendant_ids(&top);
        assert!(desc.contains(&mid) && desc.contains(&leaf));
        assert!(!doc.move_folder_to_parent(&top, &top), "移入自身拒绝");
        assert!(!doc.move_folder_to_parent(&top, &leaf), "移入子级成环拒绝");
        assert!(!doc.move_folder_to_parent(&top, "folder-99"));
        assert_eq!(
            doc.folders.iter().find(|f| f.id == top).unwrap().parent_id,
            "",
            "拒绝后不改动"
        );
        // 合法移入与移回顶层
        let other = doc.add_folder("安装工程");
        assert!(doc.move_folder_to_parent(&leaf, &other));
        assert!(doc.move_folder_to_parent(&leaf, &mid));
        // 删中间文件夹：子文件夹与其中表上移一层，不丢
        let rows_before = doc.rows.len();
        assert!(doc.delete_folder(&mid));
        assert_eq!(
            doc.folders.iter().find(|f| f.id == leaf).unwrap().parent_id,
            top,
            "子文件夹上移到被删者父级"
        );
        assert_eq!(doc.rows.len(), rows_before, "删文件夹行不动");
        assert!(doc.delete_folder(&leaf));
        assert_eq!(
            doc.sheets.iter().find(|s| s.id == s2).unwrap().folder_id,
            top,
            "表中表上移到被删者父级而非丢表"
        );
        // 同级排序：文件夹上移/下移、表上移/下移，边界拒绝
        let _f_a = doc.add_folder("A夹");
        let f_b = doc.add_folder("B夹");
        let order = |d: &ProjectDoc| {
            d.child_folders("")
                .iter()
                .map(|f| f.name.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(order(&doc), ["主体工程", "安装工程", "A夹", "B夹"]);
        assert!(doc.move_folder_sibling(&f_b, -1));
        assert_eq!(order(&doc), ["主体工程", "安装工程", "B夹", "A夹"]);
        assert!(doc.move_folder_sibling(&f_b, 1));
        assert_eq!(order(&doc), ["主体工程", "安装工程", "A夹", "B夹"]);
        assert!(!doc.move_folder_sibling(&f_b, 1), "同级末尾下移拒绝");
        assert!(!doc.move_folder_sibling(&top, -1), "同级首位上移拒绝");
        let s3 = doc.add_sheet("第三表", "");
        let s4 = doc.add_sheet("第四表", "");
        let sheet_order = |d: &ProjectDoc| {
            d.sheets_in_folder("")
                .iter()
                .map(|s| s.name.clone())
                .collect::<Vec<_>>()
        };
        // s2 在主体工程夹内，不参与顶层排序
        assert_eq!(sheet_order(&doc), ["计算表1", "第三表", "第四表"]);
        assert!(doc.move_sheet_sibling(&s4, -1));
        assert_eq!(sheet_order(&doc), ["计算表1", "第四表", "第三表"]);
        assert!(!doc.move_sheet_sibling(&s3, 1));
        assert!(doc.move_sheet_sibling(&s3, -1));
        // 排序随 Vec 序 serde 持久化往返不变
        let back = ProjectDoc::from_json_str(&serde_json::to_string(&doc).unwrap()).unwrap();
        assert_eq!(order(&back), order(&doc));
        assert_eq!(sheet_order(&back), sheet_order(&doc));
        assert_eq!(back.folders, doc.folders);
    }

    #[test]
    fn folder_parent_old_json_and_cycle_sanitize() {
        // 旧文件文件夹无 parent_id：默认顶层
        let f: CalcFolder = serde_json::from_str(r#"{"id":"folder-1","name":"主体"}"#).unwrap();
        assert_eq!(f.parent_id, "");
        // 损坏文件成环/未知父级：ensure 断环回顶层，不丢文件夹
        let mut doc = two_sheet_doc();
        doc.folders = vec![
            CalcFolder {
                id: "folder-1".into(),
                name: "甲".into(),
                parent_id: "folder-2".into(),
            },
            CalcFolder {
                id: "folder-2".into(),
                name: "乙".into(),
                parent_id: "folder-1".into(),
            },
            CalcFolder {
                id: "folder-3".into(),
                name: "丙".into(),
                parent_id: "folder-99".into(),
            },
        ];
        doc.ensure_sheets();
        assert_eq!(doc.folders.len(), 3, "不丢文件夹");
        // 无环：每个文件夹祖先链必到顶层
        for f in &doc.folders {
            let mut cur = f.parent_id.clone();
            let mut hops = 0;
            while !cur.is_empty() {
                hops += 1;
                assert!(hops <= 3, "祖先链成环未断");
                cur = doc
                    .folders
                    .iter()
                    .find(|x| x.id == cur)
                    .map(|x| x.parent_id.clone())
                    .unwrap_or_default();
            }
        }
        assert_eq!(
            doc.folders
                .iter()
                .find(|f| f.id == "folder-3")
                .unwrap()
                .parent_id,
            "",
            "未知父级回顶层"
        );
    }
}

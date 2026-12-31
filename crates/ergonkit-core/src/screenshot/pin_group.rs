//! 贴图分组与磁盘画册索引纯逻辑状态机（PinGroupRegistry）
//!
//! @description 脱离 OS IO 管理内置「默认分组（不持久化）」、初始 5 个持久化分组及用户自定义分组的
//!              元数据注册表、有序图片索引、Plan B 单窗画册循环游标、跨组迁移、缺失文件自愈与安全上限校验
//! @author Ahxin
//! @date 2026-12-31

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::common::{ErgonError, ErgonResult, PhysicalPoint};

/// 内置默认分组固定标识（纯内存模式，永不持久化图片至磁盘，不可重命名或删除）
pub const DEFAULT_GROUP_ID: &str = "default";
/// 首次初始化默认创建的持久化分组数量（分组 1 ~ 分组 5）
pub const INITIAL_PRESET_GROUP_COUNT: usize = 5;
/// 允许存在的非默认持久化分组数量上限（保持托盘与设置页极简清爽）
pub const MAX_PERSISTED_GROUPS: usize = 20;
/// 分组名称最大字符数（防超长文本污染菜单与紧凑卡片）
pub const MAX_GROUP_NAME_CHARS: usize = 24;
/// `groups.json` 清单 Schema 版本
pub const PIN_GROUP_MANIFEST_VERSION: u32 = 1;

/// 单个贴图分组的持久化元数据
///
/// @description 仅保存极轻文本与游标，不持任何像素数据；`cursor_index` 供 Plan B 画册窗切回时精准续播
/// @author Ahxin
/// @date 2026-12-31
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinGroupMeta {
    pub id: String,
    pub name: String,
    pub is_default: bool,
    #[serde(default)]
    pub cursor_index: usize,
}

/// 单个已持久化至磁盘的分组图片元数据条目（存盘于 `data/pins/<group_id>/index.json`）
///
/// @description 每条约 ~120 B 内存占用，500 张高清图仅需 ~60 KB 元数据，实现静默态零像素常驻
/// @author Ahxin
/// @date 2026-12-31
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinGroupItem {
    pub id: u64,
    pub file_name: String,
    pub width: u32,
    pub height: u32,
    pub origin: PhysicalPoint,
    #[serde(default)]
    pub file_bytes: u64,
    #[serde(default)]
    pub created_ms: u64,
}

/// 全局分组注册清单（对应 `data/pins/groups.json`）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PinGroupManifest {
    pub schema_version: u32,
    pub active_group_id: String,
    pub next_group_seq: u32,
    pub next_item_id: u64,
    pub groups: Vec<PinGroupMeta>,
}

impl Default for PinGroupManifest {
    fn default() -> Self {
        Self {
            schema_version: PIN_GROUP_MANIFEST_VERSION,
            active_group_id: String::from(DEFAULT_GROUP_ID),
            next_group_seq: (INITIAL_PRESET_GROUP_COUNT as u32) + 1,
            next_item_id: 1,
            groups: Vec::new(),
        }
    }
}

/// 单个分组内的磁盘图片索引文件（对应 `data/pins/<group_id>/index.json`）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct PinGroupIndex {
    pub items: Vec<PinGroupItem>,
}

/// 面向托盘菜单与设置页的轻量分组摘要快照
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinGroupSummary {
    pub id: String,
    pub name: String,
    pub is_default: bool,
    pub item_count: usize,
    pub total_bytes: u64,
    pub is_active: bool,
}

/// 贴图分组与 Plan B 单窗画册纯逻辑注册表
///
/// @description 严格位于 `ergonkit-core`（零 `unsafe`、零文件 IO），集中处理分组增删改名、
///              图片入组/出组/跨组流转、画册循环步进游标与磁盘死链清理
/// @author Ahxin
/// @date 2026-12-31
#[derive(Debug, Clone)]
pub struct PinGroupRegistry {
    manifest: PinGroupManifest,
    indexes: HashMap<String, Vec<PinGroupItem>>,
}

impl PinGroupRegistry {
    /// 使用本地化名称构建首次启动默认分组集合（内置默认分组 + 预设分组 1..=5）
    pub fn with_default_presets(
        default_name: &str,
        preset_name_fn: impl Fn(usize) -> String,
    ) -> Self {
        let mut groups = Vec::with_capacity(INITIAL_PRESET_GROUP_COUNT + 1);
        groups.push(PinGroupMeta {
            id: String::from(DEFAULT_GROUP_ID),
            name: sanitize_group_name(default_name, "Default"),
            is_default: true,
            cursor_index: 0,
        });

        let mut indexes = HashMap::with_capacity(INITIAL_PRESET_GROUP_COUNT);
        for i in 1..=INITIAL_PRESET_GROUP_COUNT {
            let id = format!("g_{i}");
            let fallback = format!("Group {i}");
            groups.push(PinGroupMeta {
                id: id.clone(),
                name: sanitize_group_name(&preset_name_fn(i), &fallback),
                is_default: false,
                cursor_index: 0,
            });
            indexes.insert(id, Vec::new());
        }

        Self {
            manifest: PinGroupManifest {
                schema_version: PIN_GROUP_MANIFEST_VERSION,
                active_group_id: String::from(DEFAULT_GROUP_ID),
                next_group_seq: (INITIAL_PRESET_GROUP_COUNT as u32) + 1,
                next_item_id: 1,
                groups,
            },
            indexes,
        }
    }

    /// 从磁盘反序列化清单与各组索引构建并执行严格完整性自愈
    pub fn from_loaded(
        mut manifest: PinGroupManifest,
        mut indexes: HashMap<String, Vec<PinGroupItem>>,
        default_name: &str,
    ) -> Self {
        manifest.schema_version = PIN_GROUP_MANIFEST_VERSION;

        // 1. 确保默认分组始终位于首位且标记正确
        manifest.groups.retain(|g| !g.id.is_empty());
        if let Some(pos) = manifest.groups.iter().position(|g| g.id == DEFAULT_GROUP_ID) {
            let mut def = manifest.groups.remove(pos);
            def.is_default = true;
            def.name = sanitize_group_name(default_name, "Default");
            def.cursor_index = 0;
            manifest.groups.insert(0, def);
        } else {
            manifest.groups.insert(
                0,
                PinGroupMeta {
                    id: String::from(DEFAULT_GROUP_ID),
                    name: sanitize_group_name(default_name, "Default"),
                    is_default: true,
                    cursor_index: 0,
                },
            );
        }

        // 2. 清理其余非默认组 ID 重复与游标越界，同步最大 next_item_id 与 next_group_seq
        let mut seen = Vec::with_capacity(manifest.groups.len());
        seen.push(String::from(DEFAULT_GROUP_ID));
        let mut max_item_id = manifest.next_item_id.saturating_sub(1);
        let mut max_group_seq = manifest.next_group_seq.saturating_sub(1);
        let mut clean_groups = Vec::with_capacity(manifest.groups.len());
        clean_groups.push(manifest.groups[0].clone());

        for mut g in manifest.groups.into_iter().skip(1) {
            if !is_safe_group_id(&g.id) || seen.iter().any(|s| s == &g.id) {
                continue;
            }
            if clean_groups.len() > MAX_PERSISTED_GROUPS {
                break;
            }
            g.is_default = false;
            let fallback = g.id.clone();
            g.name = sanitize_group_name(&g.name, &fallback);
            if let Some(num) = g.id.strip_prefix("g_").and_then(|s| s.parse::<u32>().ok()) {
                max_group_seq = max_group_seq.max(num);
            }
            let items = indexes.entry(g.id.clone()).or_default();
            for it in items.iter() {
                max_item_id = max_item_id.max(it.id);
            }
            if items.is_empty() {
                g.cursor_index = 0;
            } else if g.cursor_index >= items.len() {
                g.cursor_index = items.len() - 1;
            }
            seen.push(g.id.clone());
            clean_groups.push(g);
        }

        manifest.groups = clean_groups;
        manifest.next_item_id = max_item_id.saturating_add(1).max(1);
        manifest.next_group_seq = max_group_seq.saturating_add(1).max(1);

        // 丢弃孤儿索引
        indexes.retain(|k, _| k != DEFAULT_GROUP_ID && manifest.groups.iter().any(|g| g.id == *k));

        if !manifest
            .groups
            .iter()
            .any(|g| g.id == manifest.active_group_id)
        {
            manifest.active_group_id = String::from(DEFAULT_GROUP_ID);
        }

        Self { manifest, indexes }
    }

    /// 语言切换时同步更新内置默认分组显示名称（不篡改用户自定义分组名称）
    pub fn sync_default_group_label(&mut self, default_name: &str) {
        if let Some(def) = self.manifest.groups.iter_mut().find(|g| g.is_default) {
            def.name = sanitize_group_name(default_name, "Default");
        }
    }

    pub fn manifest(&self) -> &PinGroupManifest {
        &self.manifest
    }

    pub fn groups(&self) -> &[PinGroupMeta] {
        &self.manifest.groups
    }

    pub fn active_group_id(&self) -> &str {
        &self.manifest.active_group_id
    }

    pub fn active_group(&self) -> &PinGroupMeta {
        self.manifest
            .groups
            .iter()
            .find(|g| g.id == self.manifest.active_group_id)
            .unwrap_or(&self.manifest.groups[0])
    }

    pub fn is_active_default(&self) -> bool {
        self.manifest.active_group_id == DEFAULT_GROUP_ID
    }

    pub fn group_by_id(&self, id: &str) -> Option<&PinGroupMeta> {
        self.manifest.groups.iter().find(|g| g.id == id)
    }

    pub fn group_items(&self, group_id: &str) -> &[PinGroupItem] {
        self.indexes
            .get(group_id)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub fn group_item_count(&self, group_id: &str) -> usize {
        if group_id == DEFAULT_GROUP_ID {
            0
        } else {
            self.indexes.get(group_id).map_or(0, Vec::len)
        }
    }

    pub fn persisted_group_count(&self) -> usize {
        self.manifest.groups.iter().filter(|g| !g.is_default).count()
    }

    /// 切换当前激活分组，返回是否确实发生了变更
    pub fn set_active_group(&mut self, group_id: &str) -> bool {
        if self.manifest.active_group_id == group_id {
            return false;
        }
        if self.manifest.groups.iter().any(|g| g.id == group_id) {
            self.manifest.active_group_id = group_id.to_string();
            true
        } else {
            false
        }
    }

    /// 顺序切换到下一个分组（供截图遮罩 `Tab` 键防呆快速切换），返回新激活分组引用
    pub fn cycle_active_group(&mut self) -> &PinGroupMeta {
        let len = self.manifest.groups.len();
        if len > 1 {
            let cur = self
                .manifest
                .groups
                .iter()
                .position(|g| g.id == self.manifest.active_group_id)
                .unwrap_or(0);
            let next = (cur + 1) % len;
            self.manifest.active_group_id = self.manifest.groups[next].id.clone();
        }
        self.active_group()
    }

    /// 分配下一个全局单调递增图片 ID（供异步写盘命名使用）
    pub fn allocate_item_id(&mut self) -> u64 {
        let id = self.manifest.next_item_id.max(1);
        self.manifest.next_item_id = id.saturating_add(1);
        id
    }

    /// 新建用户自定义持久化分组
    pub fn add_group(&mut self, raw_name: &str) -> ErgonResult<&PinGroupMeta> {
        if self.persisted_group_count() >= MAX_PERSISTED_GROUPS {
            return Err(ErgonError::Config(format!(
                "最多支持 {MAX_PERSISTED_GROUPS} 个持久化分组"
            )));
        }
        let cleaned = trim_and_clamp_name(raw_name);
        if cleaned.is_empty() {
            return Err(ErgonError::Config(String::from("分组名称不能为空")));
        }
        let seq = self.manifest.next_group_seq.max(1);
        self.manifest.next_group_seq = seq.saturating_add(1);
        let id = format!("g_{seq}");
        self.indexes.insert(id.clone(), Vec::new());
        self.manifest.groups.push(PinGroupMeta {
            id,
            name: cleaned,
            is_default: false,
            cursor_index: 0,
        });
        Ok(&self.manifest.groups[self.manifest.groups.len() - 1])
    }

    /// 重命名非默认持久化分组
    pub fn rename_group(&mut self, group_id: &str, raw_name: &str) -> ErgonResult<String> {
        if group_id == DEFAULT_GROUP_ID {
            return Err(ErgonError::Config(String::from("默认分组不可重命名")));
        }
        let cleaned = trim_and_clamp_name(raw_name);
        if cleaned.is_empty() {
            return Err(ErgonError::Config(String::from("分组名称不能为空")));
        }
        let grp = self
            .manifest
            .groups
            .iter_mut()
            .find(|g| g.id == group_id && !g.is_default)
            .ok_or_else(|| ErgonError::Config(String::from("目标分组不存在")))?;
        grp.name = cleaned.clone();
        Ok(cleaned)
    }

    /// 清空指定非默认分组的全部索引记录，返回待删除的磁盘文件名列表
    pub fn clear_group(&mut self, group_id: &str) -> Vec<String> {
        if group_id == DEFAULT_GROUP_ID {
            return Vec::new();
        }
        if let Some(grp) = self.manifest.groups.iter_mut().find(|g| g.id == group_id) {
            grp.cursor_index = 0;
        }
        if let Some(items) = self.indexes.get_mut(group_id) {
            let files = items.iter().map(|i| i.file_name.clone()).collect();
            items.clear();
            items.shrink_to_fit();
            files
        } else {
            Vec::new()
        }
    }

    /// 删除非默认分组；若删除的是当前激活分组，自动回退至默认分组
    pub fn delete_group(&mut self, group_id: &str) -> ErgonResult<(String, Vec<String>)> {
        if group_id == DEFAULT_GROUP_ID {
            return Err(ErgonError::Config(String::from("默认分组不可删除")));
        }
        let pos = self
            .manifest
            .groups
            .iter()
            .position(|g| g.id == group_id && !g.is_default)
            .ok_or_else(|| ErgonError::Config(String::from("目标分组不存在")))?;
        let removed = self.manifest.groups.remove(pos);
        let files = self
            .indexes
            .remove(group_id)
            .map(|items| items.into_iter().map(|i| i.file_name).collect())
            .unwrap_or_default();
        if self.manifest.active_group_id == group_id {
            self.manifest.active_group_id = String::from(DEFAULT_GROUP_ID);
        }
        Ok((removed.name, files))
    }

    /// 向指定非默认分组追加一条已/待持久化图片记录，并将画册游标定位至该最新图
    pub fn append_item(&mut self, group_id: &str, item: PinGroupItem) -> Option<(usize, usize)> {
        if group_id == DEFAULT_GROUP_ID || self.group_by_id(group_id).is_none() {
            return None;
        }
        if item.id >= self.manifest.next_item_id {
            self.manifest.next_item_id = item.id.saturating_add(1);
        }
        let items = self.indexes.entry(group_id.to_string()).or_default();
        items.push(item);
        let len = items.len();
        let idx = len - 1;
        if let Some(grp) = self.manifest.groups.iter_mut().find(|g| g.id == group_id) {
            grp.cursor_index = idx;
        }
        Some((idx, len))
    }

    /// 将指定分组的画册游标定位到某张指定图片 ID
    pub fn locate_item(&mut self, group_id: &str, item_id: u64) -> Option<(usize, usize, &PinGroupItem)> {
        let items = self.indexes.get(group_id)?;
        let pos = items.iter().position(|it| it.id == item_id)?;
        let len = items.len();
        if let Some(grp) = self.manifest.groups.iter_mut().find(|g| g.id == group_id) {
            grp.cursor_index = pos;
        }
        self.indexes
            .get(group_id)
            .and_then(|v| v.get(pos))
            .map(|it| (pos, len, it))
    }

    /// 读取指定分组当前游标指向的图片（自动钳位防止越界）
    pub fn current_item(&mut self, group_id: &str) -> Option<(usize, usize, &PinGroupItem)> {
        let len = self.indexes.get(group_id).map_or(0, Vec::len);
        if len == 0 {
            return None;
        }
        let idx = self
            .manifest
            .groups
            .iter_mut()
            .find(|g| g.id == group_id)
            .map(|g| {
                if g.cursor_index >= len {
                    g.cursor_index = len - 1;
                }
                g.cursor_index
            })?;
        self.indexes
            .get(group_id)
            .and_then(|v| v.get(idx))
            .map(|it| (idx, len, it))
    }

    /// Plan B 单窗画册循环翻页（`delta = -1` 向前/更旧，`delta = +1` 向后/更新），自动环绕并记住游标
    pub fn step_cursor(
        &mut self,
        group_id: &str,
        delta: isize,
    ) -> Option<(usize, usize, &PinGroupItem)> {
        let len = self.indexes.get(group_id).map_or(0, Vec::len);
        if len == 0 {
            return None;
        }
        let len_isize = len as isize;
        let next_idx = self
            .manifest
            .groups
            .iter_mut()
            .find(|g| g.id == group_id)
            .map(|g| {
                let cur = g.cursor_index.min(len - 1) as isize;
                let wrapped = (cur + delta).rem_euclid(len_isize) as usize;
                g.cursor_index = wrapped;
                wrapped
            })?;
        self.indexes
            .get(group_id)
            .and_then(|v| v.get(next_idx))
            .map(|it| (next_idx, len, it))
    }

    /// 按条目 ID 移除指定分组中的图片记录，并平滑修正画册游标
    pub fn remove_item(&mut self, group_id: &str, item_id: u64) -> Option<PinGroupItem> {
        let items = self.indexes.get_mut(group_id)?;
        let pos = items.iter().position(|it| it.id == item_id)?;
        let removed = items.remove(pos);
        let new_len = items.len();
        if let Some(grp) = self.manifest.groups.iter_mut().find(|g| g.id == group_id) {
            if new_len == 0 {
                grp.cursor_index = 0;
            } else if grp.cursor_index >= new_len {
                grp.cursor_index = new_len - 1;
            } else if pos < grp.cursor_index {
                grp.cursor_index = grp.cursor_index.saturating_sub(1);
            }
        }
        Some(removed)
    }

    /// 校验并静默清理用户手工删除的失效磁盘文件索引，返回被清理的条数
    pub fn prune_missing_items(
        &mut self,
        group_id: &str,
        mut file_exists: impl FnMut(&str) -> bool,
    ) -> usize {
        let Some(items) = self.indexes.get_mut(group_id) else {
            return 0;
        };
        let before = items.len();
        items.retain(|it| file_exists(&it.file_name));
        let removed = before.saturating_sub(items.len());
        if removed > 0 {
            let new_len = items.len();
            if let Some(grp) = self.manifest.groups.iter_mut().find(|g| g.id == group_id) {
                grp.cursor_index = if new_len == 0 {
                    0
                } else {
                    grp.cursor_index.min(new_len - 1)
                };
            }
        }
        removed
    }

    /// 导出供托盘与设置页展示的轻量分组摘要列表
    pub fn summaries(&self) -> Vec<PinGroupSummary> {
        self.manifest
            .groups
            .iter()
            .map(|g| {
                let (item_count, total_bytes) = if g.is_default {
                    (0, 0)
                } else if let Some(items) = self.indexes.get(&g.id) {
                    (
                        items.len(),
                        items.iter().map(|i| i.file_bytes).sum::<u64>(),
                    )
                } else {
                    (0, 0)
                };
                PinGroupSummary {
                    id: g.id.clone(),
                    name: g.name.clone(),
                    is_default: g.is_default,
                    item_count,
                    total_bytes,
                    is_active: g.id == self.manifest.active_group_id,
                }
            })
            .collect()
    }

    /// 生成指定分组的序列化索引结构（供原子写入 `index.json`）
    pub fn build_group_index(&self, group_id: &str) -> PinGroupIndex {
        PinGroupIndex {
            items: self.group_items(group_id).to_vec(),
        }
    }
}

/// 格式化画册窗左上角 HUD 文案（按贴图视口宽度自适应降级，彻底杜绝窄窗溢出）
///
/// @description 宽度 ≥ 180px 显示 `分组名 · 3/12`（由 DirectWrite 省略号兜底），宽度 68..180px 收敛为 `3/12`，
///              极窄（< 44px）返回 `None` 避免遮挡主体画面
/// @author Ahxin
/// @date 2026-12-31
pub fn format_gallery_hud_label(
    group_name: &str,
    index_zero_based: usize,
    total: usize,
    viewport_width_px: f32,
) -> Option<String> {
    if total == 0 || viewport_width_px < 44.0 {
        return None;
    }
    let counter = format!("{}/{}", index_zero_based.saturating_add(1).min(total), total);
    if viewport_width_px >= 180.0 && !group_name.is_empty() {
        Some(format!("{group_name} · {counter}"))
    } else {
        Some(counter)
    }
}

/// 校验分组目录 ID 仅包含安全 ASCII 字母/数字/下划线/连字符，防止路径穿越
pub fn is_safe_group_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 32
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn trim_and_clamp_name(raw: &str) -> String {
    let trimmed = raw
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_GROUP_NAME_CHARS)
        .collect::<String>();
    trimmed.trim().to_string()
}

fn sanitize_group_name(raw: &str, fallback: &str) -> String {
    let cleaned = trim_and_clamp_name(raw);
    if cleaned.is_empty() {
        fallback.to_string()
    } else {
        cleaned
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn sample_item(id: u64) -> PinGroupItem {
        PinGroupItem {
            id,
            file_name: format!("20261231_165500_{id:04}.png"),
            width: 800,
            height: 600,
            origin: PhysicalPoint::new(100, 100),
            file_bytes: 120_000,
            created_ms: 1_700_000_000_000 + id,
        }
    }

    #[test]
    fn default_presets_create_default_plus_five_persisted_groups() {
        let reg = PinGroupRegistry::with_default_presets("默认分组", |i| format!("分组 {i}"));
        assert_eq!(reg.groups().len(), 6);
        assert!(reg.is_active_default());
        assert_eq!(reg.active_group().id, DEFAULT_GROUP_ID);
        assert_eq!(reg.persisted_group_count(), 5);
        assert_eq!(reg.groups()[1].id, "g_1");
        assert_eq!(reg.groups()[5].name, "分组 5");
    }

    #[test]
    fn gallery_cursor_steps_cyclically_and_recovers_on_delete_and_prune() {
        let mut reg = PinGroupRegistry::with_default_presets("Default", |i| format!("Group {i}"));
        assert!(reg.set_active_group("g_1"));
        assert!(!reg.is_active_default());

        assert_eq!(reg.append_item("g_1", sample_item(1)), Some((0, 1)));
        assert_eq!(reg.append_item("g_1", sample_item(2)), Some((1, 2)));
        assert_eq!(reg.append_item("g_1", sample_item(3)), Some((2, 3)));

        // 最新追加后游标停在末位 (index=2, id=3)
        let (idx, total, it) = reg.current_item("g_1").unwrap();
        assert_eq!((idx, total, it.id), (2, 3, 3));

        // 向前步进 -1 -> index=1 (id=2)，继续 -1 -> index=0，继续 -1 环绕到 index=2
        assert_eq!(reg.step_cursor("g_1", -1).unwrap().2.id, 2);
        assert_eq!(reg.step_cursor("g_1", -1).unwrap().2.id, 1);
        assert_eq!(reg.step_cursor("g_1", -1).unwrap().2.id, 3);
        assert_eq!(reg.step_cursor("g_1", 1).unwrap().2.id, 1);

        // 模拟用户手工删除了第 2 张文件
        let pruned = reg.prune_missing_items("g_1", |f| !f.ends_with("_0002.png"));
        assert_eq!(pruned, 1);
        assert_eq!(reg.group_item_count("g_1"), 2);

        // 删除当前项并确认游标不越界
        let removed = reg.remove_item("g_1", 1).unwrap();
        assert_eq!(removed.id, 1);
        let (idx2, total2, it2) = reg.current_item("g_1").unwrap();
        assert_eq!((idx2, total2, it2.id), (0, 1, 3));
    }

    #[test]
    fn custom_group_lifecycle_and_safety_guards() {
        let mut reg = PinGroupRegistry::with_default_presets("Default", |i| format!("Group {i}"));
        assert!(reg.rename_group(DEFAULT_GROUP_ID, "Hack").is_err());
        assert!(reg.delete_group(DEFAULT_GROUP_ID).is_err());
        assert!(reg.add_group("   ").is_err());

        let added_id = reg.add_group("  线上排障  ").unwrap().id.clone();
        assert_eq!(added_id, "g_6");
        assert!(reg.set_active_group(&added_id));
        reg.rename_group(&added_id, "生产排障日志").unwrap();
        assert_eq!(reg.active_group().name, "生产排障日志");

        // 删除当前激活组应自动回退至默认分组
        let (old_name, _) = reg.delete_group(&added_id).unwrap();
        assert_eq!(old_name, "生产排障日志");
        assert!(reg.is_active_default());

        // 路径穿越 ID 校验
        assert!(is_safe_group_id("g_1"));
        assert!(!is_safe_group_id("../evil"));
        assert!(!is_safe_group_id("a/b"));
    }

    #[test]
    fn gallery_hud_label_adapts_to_narrow_viewports_without_overflow() {
        assert_eq!(
            format_gallery_hud_label("分组 1", 2, 12, 320.0).as_deref(),
            Some("分组 1 · 3/12")
        );
        assert_eq!(
            format_gallery_hud_label("分组 1", 2, 12, 120.0).as_deref(),
            Some("3/12")
        );
        assert_eq!(format_gallery_hud_label("分组 1", 2, 12, 36.0), None);
    }
}

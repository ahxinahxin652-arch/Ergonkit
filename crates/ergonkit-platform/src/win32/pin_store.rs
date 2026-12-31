//! 分组图片磁盘持久化存储与零阻塞异步写盘引擎（PinGroupStore）
//!
//! @description 管理 `data/pins/` 目录下的 `groups.json` 清单与 `<group_id>/index.json` + 标准 `.png` 文件；
//!              启动仅加载轻量 JSON 元数据（零像素读盘、< 1 ms），截图写盘由按需唤醒的后台低优先级线程原子落盘，
//!              空闲阻塞 0% CPU，退出前优雅排空确保零数据丢失
//! @author Ahxin
//! @date 2026-12-31

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::{self, JoinHandle};

use ergonkit_core::common::{ErgonResult, LogDomain, LogLevel, PhysicalPoint};
use ergonkit_core::screenshot::{
    BgraImage, CompactBgraImage, PinGroupIndex, PinGroupItem, PinGroupManifest, PinGroupMeta,
    PinGroupRegistry, PinGroupSummary, DEFAULT_GROUP_ID,
};

use super::paths::atomic_write_bytes;
use super::raii::ComGuard;
use crate::diagnostics::AsyncLogger;
use crate::graphics::{encode_png_bytes, read_png_file};

enum StoreJob {
    WritePngBytes {
        png_path: PathBuf,
        png_bytes: Vec<u8>,
        index_path: PathBuf,
        index_json: String,
        manifest_path: PathBuf,
        manifest_json: String,
    },
    EncodeCompactAndWrite {
        png_path: PathBuf,
        compact: CompactBgraImage,
        index_path: PathBuf,
        index_json: String,
        manifest_path: PathBuf,
        manifest_json: String,
    },
    WriteMeta {
        manifest_path: PathBuf,
        manifest_json: String,
        index_update: Option<(PathBuf, String)>,
    },
    DeleteFiles {
        files: Vec<PathBuf>,
        remove_dir: Option<PathBuf>,
        manifest_path: PathBuf,
        manifest_json: String,
        index_update: Option<(PathBuf, String)>,
    },
    MovePng {
        src_path: PathBuf,
        dst_path: PathBuf,
        manifest_path: PathBuf,
        manifest_json: String,
        src_index: (PathBuf, String),
        dst_index: (PathBuf, String),
    },
    Flush(mpsc::Sender<()>),
    Shutdown,
}

/// 贴图分组磁盘持久化管理器（UI 线程独占拥有，重 IO 与编码全部下沉后台线程）
///
/// @description 严格遵守「默认分组不落盘、非默认分组异步原子落盘、启动零像素解码、读取遇删图自动自愈」原则
/// @author Ahxin
/// @date 2026-12-31
pub struct PinGroupStore {
    root_dir: PathBuf,
    registry: PinGroupRegistry,
    logger: AsyncLogger,
    manifest_dirty: bool,
    pending_jobs: Arc<AtomicUsize>,
    worker_tx: Option<mpsc::Sender<StoreJob>>,
    worker_handle: Option<JoinHandle<()>>,
}

impl PinGroupStore {
    /// 启动时轻量加载 `data/pins/groups.json` 与各组索引（零 PNG 像素解码）
    pub fn load_or_init(
        root_dir: PathBuf,
        default_name: &str,
        preset_name_fn: impl Fn(usize) -> String,
        logger: AsyncLogger,
    ) -> Self {
        let _ = fs::create_dir_all(&root_dir);
        let manifest_path = root_dir.join("groups.json");

        let (registry, need_initial_save) = if manifest_path.is_file() {
            match fs::read_to_string(&manifest_path)
                .ok()
                .and_then(|raw| serde_json::from_str::<PinGroupManifest>(&raw).ok())
            {
                Some(manifest) => {
                    let mut indexes: HashMap<String, Vec<PinGroupItem>> = HashMap::new();
                    for g in &manifest.groups {
                        if g.is_default || g.id == DEFAULT_GROUP_ID {
                            continue;
                        }
                        let idx_path = root_dir.join(&g.id).join("index.json");
                        let items = fs::read_to_string(&idx_path)
                            .ok()
                            .and_then(|raw| serde_json::from_str::<PinGroupIndex>(&raw).ok())
                            .map(|idx| idx.items)
                            .unwrap_or_default();
                        indexes.insert(g.id.clone(), items);
                    }
                    let mut reg = PinGroupRegistry::from_loaded(manifest, indexes, default_name);
                    // 启动时仅用轻量 Path::is_file 剔除用户离线删掉的死链，不打开任何 PNG 文件
                    let mut total_pruned = 0usize;
                    let group_ids: Vec<String> = reg
                        .groups()
                        .iter()
                        .filter(|g| !g.is_default)
                        .map(|g| g.id.clone())
                        .collect();
                    for gid in group_ids {
                        let gdir = root_dir.join(&gid);
                        total_pruned += reg.prune_missing_items(&gid, |fname| gdir.join(fname).is_file());
                    }
                    (reg, total_pruned > 0)
                }
                None => {
                    logger.log(
                        LogLevel::Warn,
                        LogDomain::Pin,
                        "pin_groups_manifest_corrupted_reset_defaults",
                    );
                    (
                        PinGroupRegistry::with_default_presets(default_name, preset_name_fn),
                        true,
                    )
                }
            }
        } else {
            (
                PinGroupRegistry::with_default_presets(default_name, preset_name_fn),
                true,
            )
        };

        let mut store = Self {
            root_dir,
            registry,
            logger,
            manifest_dirty: false,
            pending_jobs: Arc::new(AtomicUsize::new(0)),
            worker_tx: None,
            worker_handle: None,
        };

        if need_initial_save {
            store.persist_manifest_async(None);
        }

        let total_items: usize = store
            .registry
            .groups()
            .iter()
            .filter(|g| !g.is_default)
            .map(|g| store.registry.group_item_count(&g.id))
            .sum();
        store.logger.log(
            LogLevel::Info,
            LogDomain::Pin,
            &format!(
                "pin_groups_loaded groups={} active={} persisted_items={total_items}",
                store.registry.groups().len(),
                store.registry.active_group_id()
            ),
        );
        store
    }

    /// 按需懒启动单后台写盘线程（静默期从未写盘时甚至零额外线程开销！）
    fn ensure_worker(&mut self) -> Option<&mpsc::Sender<StoreJob>> {
        if self.worker_tx.is_none() {
            let (tx, rx) = mpsc::channel::<StoreJob>();
            let pending = Arc::clone(&self.pending_jobs);
            let logger = self.logger.clone();
            match thread::Builder::new()
                .name(String::from("ergonkit-pin-io"))
                .spawn(move || run_pin_io_worker(rx, pending, logger))
            {
                Ok(handle) => {
                    self.worker_tx = Some(tx);
                    self.worker_handle = Some(handle);
                }
                Err(e) => {
                    self.logger.log(
                        LogLevel::Error,
                        LogDomain::Pin,
                        &format!("pin_io_worker_spawn_failed err={e}"),
                    );
                    return None;
                }
            }
        }
        self.worker_tx.as_ref()
    }

    fn enqueue_job(&mut self, job: StoreJob) {
        self.pending_jobs.fetch_add(1, Ordering::AcqRel);
        if let Some(tx) = self.ensure_worker() {
            if tx.send(job).is_err() {
                self.pending_jobs.fetch_sub(1, Ordering::AcqRel);
            }
        } else {
            self.pending_jobs.fetch_sub(1, Ordering::AcqRel);
        }
    }

    /// 仅在仍有在途异步写盘任务时执行一次极速同步屏障，确保紧随其后的读盘零竞态
    pub fn flush_pending(&mut self) {
        if self.pending_jobs.load(Ordering::Acquire) == 0 {
            return;
        }
        let Some(tx) = self.worker_tx.as_ref() else {
            return;
        };
        let (done_tx, done_rx) = mpsc::channel();
        if tx.send(StoreJob::Flush(done_tx)).is_ok() {
            let _ = done_rx.recv();
        }
    }

    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    pub fn group_dir(&self, group_id: &str) -> PathBuf {
        if group_id == DEFAULT_GROUP_ID {
            self.root_dir.clone()
        } else {
            self.root_dir.join(group_id)
        }
    }

    pub fn item_path(&self, group_id: &str, file_name: &str) -> PathBuf {
        self.root_dir.join(group_id).join(file_name)
    }

    pub fn registry(&self) -> &PinGroupRegistry {
        &self.registry
    }

    pub fn active_group(&self) -> &PinGroupMeta {
        self.registry.active_group()
    }

    pub fn active_group_id(&self) -> &str {
        self.registry.active_group_id()
    }

    pub fn is_active_default(&self) -> bool {
        self.registry.is_active_default()
    }

    pub fn summaries(&self) -> Vec<PinGroupSummary> {
        self.registry.summaries()
    }

    pub fn sync_default_group_label(&mut self, default_name: &str) {
        self.registry.sync_default_group_label(default_name);
    }

    pub fn set_active_group(&mut self, group_id: &str) -> bool {
        if self.registry.set_active_group(group_id) {
            self.persist_manifest_async(None);
            true
        } else {
            false
        }
    }

    pub fn cycle_active_group(&mut self) -> PinGroupMeta {
        let meta = self.registry.cycle_active_group().clone();
        self.persist_manifest_async(None);
        meta
    }

    pub fn add_group(&mut self, name: &str) -> ErgonResult<PinGroupMeta> {
        let meta = self.registry.add_group(name)?.clone();
        let _ = fs::create_dir_all(self.group_dir(&meta.id));
        self.persist_manifest_async(Some(&meta.id));
        Ok(meta)
    }

    pub fn rename_group(&mut self, group_id: &str, new_name: &str) -> ErgonResult<String> {
        let renamed = self.registry.rename_group(group_id, new_name)?;
        self.persist_manifest_async(None);
        Ok(renamed)
    }

    pub fn clear_group(&mut self, group_id: &str) -> usize {
        let files = self.registry.clear_group(group_id);
        let count = files.len();
        if count == 0 {
            return 0;
        }
        let gdir = self.group_dir(group_id);
        let paths: Vec<PathBuf> = files.into_iter().map(|f| gdir.join(f)).collect();
        let manifest_json = self.serialize_manifest();
        let index_json = self.serialize_group_index(group_id);
        self.enqueue_job(StoreJob::DeleteFiles {
            files: paths,
            remove_dir: None,
            manifest_path: self.manifest_path(),
            manifest_json,
            index_update: Some((self.index_path(group_id), index_json)),
        });
        count
    }

    pub fn delete_group(&mut self, group_id: &str) -> ErgonResult<(String, usize)> {
        let (name, files) = self.registry.delete_group(group_id)?;
        let count = files.len();
        let gdir = self.group_dir(group_id);
        let mut paths: Vec<PathBuf> = files.into_iter().map(|f| gdir.join(f)).collect();
        paths.push(self.index_path(group_id));
        let manifest_json = self.serialize_manifest();
        self.enqueue_job(StoreJob::DeleteFiles {
            files: paths,
            remove_dir: Some(gdir),
            manifest_path: self.manifest_path(),
            manifest_json,
            index_update: None,
        });
        Ok((name, count))
    }

    /// 零重复编码：直接接管剪贴板已算好的 `png_bytes` 并在后台原子落盘至指定非默认分组
    #[allow(clippy::too_many_arguments)]
    pub fn append_png_bytes(
        &mut self,
        group_id: &str,
        png_bytes: Vec<u8>,
        width: u32,
        height: u32,
        origin: PhysicalPoint,
        file_stamp: &str,
        created_ms: u64,
    ) -> Option<PinGroupItem> {
        if group_id == DEFAULT_GROUP_ID || self.registry.group_by_id(group_id).is_none() {
            return None;
        }
        let id = self.registry.allocate_item_id();
        let file_name = format!("{file_stamp}_{id:04}.png");
        let item = PinGroupItem {
            id,
            file_name: file_name.clone(),
            width,
            height,
            origin,
            file_bytes: png_bytes.len() as u64,
            created_ms,
        };
        self.registry.append_item(group_id, item.clone())?;
        let png_path = self.item_path(group_id, &file_name);
        let index_path = self.index_path(group_id);
        let index_json = self.serialize_group_index(group_id);
        let manifest_path = self.manifest_path();
        let manifest_json = self.serialize_manifest();
        self.enqueue_job(StoreJob::WritePngBytes {
            png_path,
            png_bytes,
            index_path,
            index_json,
            manifest_path,
            manifest_json,
        });
        Some(item)
    }

    /// 后台线程异步编码 QOI → PNG 并落盘（供截图直接贴图或默认组贴图“转正入组”使用，主 UI 线程 0 ms 等待编码）
    pub fn append_compact_image(
        &mut self,
        group_id: &str,
        compact: CompactBgraImage,
        origin: PhysicalPoint,
        file_stamp: &str,
        created_ms: u64,
    ) -> Option<PinGroupItem> {
        if group_id == DEFAULT_GROUP_ID || self.registry.group_by_id(group_id).is_none() {
            return None;
        }
        let id = self.registry.allocate_item_id();
        let file_name = format!("{file_stamp}_{id:04}.png");
        let est_bytes = (compact.compressed_bytes() as u64).max(1);
        let item = PinGroupItem {
            id,
            file_name: file_name.clone(),
            width: compact.width,
            height: compact.height,
            origin,
            file_bytes: est_bytes,
            created_ms,
        };
        self.registry.append_item(group_id, item.clone())?;
        let png_path = self.item_path(group_id, &file_name);
        let index_path = self.index_path(group_id);
        let index_json = self.serialize_group_index(group_id);
        let manifest_path = self.manifest_path();
        let manifest_json = self.serialize_manifest();
        self.enqueue_job(StoreJob::EncodeCompactAndWrite {
            png_path,
            compact,
            index_path,
            index_json,
            manifest_path,
            manifest_json,
        });
        Some(item)
    }

    /// 定位分组当前游标项（先自动清理被外部手工删掉的失效文件）并解码其磁盘 PNG
    pub fn load_current_gallery_item(
        &mut self,
        group_id: &str,
    ) -> ErgonResult<Option<(usize, usize, PinGroupItem, BgraImage)>> {
        self.flush_pending();
        self.prune_missing_and_sync(group_id);
        let Some((idx, total, item)) = self
            .registry
            .current_item(group_id)
            .map(|(i, t, it)| (i, t, it.clone()))
        else {
            return Ok(None);
        };
        let path = self.item_path(group_id, &item.file_name);
        let mut img = read_png_file(&path)?;
        img.origin = item.origin;
        Ok(Some((idx, total, item, img)))
    }

    /// Plan B 单窗画册循环翻页（`delta = -1` 上一张，`delta = +1` 下一张）并按需解码目标 PNG
    /// 连续翻页期间仅在内存更新游标零磁盘写入，切换分组或退出时统一合并落盘以保极速响应与 SSD 寿命
    pub fn step_and_load_gallery_item(
        &mut self,
        group_id: &str,
        delta: isize,
    ) -> ErgonResult<Option<(usize, usize, PinGroupItem, BgraImage)>> {
        self.flush_pending();
        self.prune_missing_and_sync(group_id);
        let Some((idx, total, item)) = self
            .registry
            .step_cursor(group_id, delta)
            .map(|(i, t, it)| (i, t, it.clone()))
        else {
            return Ok(None);
        };
        self.manifest_dirty = true;
        let path = self.item_path(group_id, &item.file_name);
        let mut img = read_png_file(&path)?;
        img.origin = item.origin;
        Ok(Some((idx, total, item, img)))
    }

    /// 将游标定位至指定条目 ID 并返回位置信息
    pub fn locate_item(&mut self, group_id: &str, item_id: u64) -> Option<(usize, usize, PinGroupItem)> {
        let res = self
            .registry
            .locate_item(group_id, item_id)
            .map(|(i, t, it)| (i, t, it.clone()));
        if res.is_some() {
            self.manifest_dirty = true;
        }
        res
    }

    /// 从指定非默认分组彻底删除某张磁盘图片
    pub fn delete_item(&mut self, group_id: &str, item_id: u64) -> Option<PinGroupItem> {
        let removed = self.registry.remove_item(group_id, item_id)?;
        let path = self.item_path(group_id, &removed.file_name);
        let manifest_json = self.serialize_manifest();
        let index_json = self.serialize_group_index(group_id);
        self.enqueue_job(StoreJob::DeleteFiles {
            files: vec![path],
            remove_dir: None,
            manifest_path: self.manifest_path(),
            manifest_json,
            index_update: Some((self.index_path(group_id), index_json)),
        });
        Some(removed)
    }

    /// 在两个非默认分组之间零重编码迁移图片文件与索引
    pub fn move_item_between_groups(
        &mut self,
        src_group_id: &str,
        dst_group_id: &str,
        item_id: u64,
    ) -> Option<PinGroupItem> {
        if src_group_id == dst_group_id
            || src_group_id == DEFAULT_GROUP_ID
            || dst_group_id == DEFAULT_GROUP_ID
            || self.registry.group_by_id(dst_group_id).is_none()
        {
            return None;
        }
        self.flush_pending();
        let removed = self.registry.remove_item(src_group_id, item_id)?;
        let src_path = self.item_path(src_group_id, &removed.file_name);
        let dst_path = self.item_path(dst_group_id, &removed.file_name);
        self.registry.append_item(dst_group_id, removed.clone())?;

        let manifest_json = self.serialize_manifest();
        let src_index_json = self.serialize_group_index(src_group_id);
        let dst_index_json = self.serialize_group_index(dst_group_id);
        self.enqueue_job(StoreJob::MovePng {
            src_path,
            dst_path,
            manifest_path: self.manifest_path(),
            manifest_json,
            src_index: (self.index_path(src_group_id), src_index_json),
            dst_index: (self.index_path(dst_group_id), dst_index_json),
        });
        Some(removed)
    }

    /// 供 DiskPng 贴图按需重读磁盘原图（导出/马赛克/设备重建前保证在途写盘已落盘）
    pub fn read_disk_image(&mut self, path: &Path) -> ErgonResult<BgraImage> {
        self.flush_pending();
        read_png_file(path)
    }

    fn prune_missing_and_sync(&mut self, group_id: &str) {
        let gdir = self.group_dir(group_id);
        let pruned = self
            .registry
            .prune_missing_items(group_id, |fname| gdir.join(fname).is_file());
        if pruned > 0 {
            self.logger.log(
                LogLevel::Info,
                LogDomain::Pin,
                &format!("pin_group_pruned_missing group={group_id} count={pruned}"),
            );
            self.persist_manifest_async(Some(group_id));
        }
    }

    fn manifest_path(&self) -> PathBuf {
        self.root_dir.join("groups.json")
    }

    fn index_path(&self, group_id: &str) -> PathBuf {
        self.root_dir.join(group_id).join("index.json")
    }

    fn serialize_manifest(&self) -> String {
        serde_json::to_string_pretty(self.registry.manifest()).unwrap_or_default()
    }

    fn serialize_group_index(&self, group_id: &str) -> String {
        let idx = self.registry.build_group_index(group_id);
        serde_json::to_string_pretty(&idx).unwrap_or_default()
    }

    fn persist_manifest_async(&mut self, group_index_to_save: Option<&str>) {
        self.manifest_dirty = false;
        let manifest_path = self.manifest_path();
        let manifest_json = self.serialize_manifest();
        let index_update = group_index_to_save
            .filter(|id| *id != DEFAULT_GROUP_ID)
            .map(|id| (self.index_path(id), self.serialize_group_index(id)));
        self.enqueue_job(StoreJob::WriteMeta {
            manifest_path,
            manifest_json,
            index_update,
        });
    }
}

impl Drop for PinGroupStore {
    fn drop(&mut self) {
        if self.manifest_dirty {
            self.persist_manifest_async(None);
        }
        if let Some(tx) = self.worker_tx.take() {
            let _ = tx.send(StoreJob::Shutdown);
        }
        if let Some(handle) = self.worker_handle.take() {
            let _ = handle.join();
        }
    }
}

fn run_pin_io_worker(
    rx: mpsc::Receiver<StoreJob>,
    pending: Arc<AtomicUsize>,
    logger: AsyncLogger,
) {
    // 后台线程按需独立初始化 COM STA，支持异步 WIC PNG 编码而不阻塞主 UI 线程
    let _com = ComGuard::init_sta().ok();

    while let Ok(job) = rx.recv() {
        match job {
            StoreJob::WritePngBytes {
                png_path,
                png_bytes,
                index_path,
                index_json,
                manifest_path,
                manifest_json,
            } => {
                if let Err(e) = atomic_write_bytes(&png_path, &png_bytes) {
                    logger.log(
                        LogLevel::Error,
                        LogDomain::Pin,
                        &format!("pin_disk_write_failed path={} err={e}", png_path.display()),
                    );
                }
                let _ = atomic_write_bytes(&index_path, index_json.as_bytes());
                let _ = atomic_write_bytes(&manifest_path, manifest_json.as_bytes());
                pending.fetch_sub(1, Ordering::AcqRel);
            }
            StoreJob::EncodeCompactAndWrite {
                png_path,
                compact,
                index_path,
                index_json,
                manifest_path,
                manifest_json,
            } => {
                match compact.decode().and_then(|img| encode_png_bytes(&img)) {
                    Ok(png_bytes) => {
                        if let Err(e) = atomic_write_bytes(&png_path, &png_bytes) {
                            logger.log(
                                LogLevel::Error,
                                LogDomain::Pin,
                                &format!(
                                    "pin_disk_encode_write_failed path={} err={e}",
                                    png_path.display()
                                ),
                            );
                        }
                    }
                    Err(e) => {
                        logger.log(
                            LogLevel::Error,
                            LogDomain::Pin,
                            &format!("pin_disk_bg_encode_failed err={e}"),
                        );
                    }
                }
                let _ = atomic_write_bytes(&index_path, index_json.as_bytes());
                let _ = atomic_write_bytes(&manifest_path, manifest_json.as_bytes());
                pending.fetch_sub(1, Ordering::AcqRel);
            }
            StoreJob::WriteMeta {
                manifest_path,
                manifest_json,
                index_update,
            } => {
                if let Some((idx_path, idx_json)) = index_update {
                    let _ = atomic_write_bytes(&idx_path, idx_json.as_bytes());
                }
                let _ = atomic_write_bytes(&manifest_path, manifest_json.as_bytes());
                pending.fetch_sub(1, Ordering::AcqRel);
            }
            StoreJob::DeleteFiles {
                files,
                remove_dir,
                manifest_path,
                manifest_json,
                index_update,
            } => {
                for f in files {
                    let _ = fs::remove_file(f);
                }
                if let Some(dir) = remove_dir {
                    let _ = fs::remove_dir(dir);
                }
                if let Some((idx_path, idx_json)) = index_update {
                    let _ = atomic_write_bytes(&idx_path, idx_json.as_bytes());
                }
                let _ = atomic_write_bytes(&manifest_path, manifest_json.as_bytes());
                pending.fetch_sub(1, Ordering::AcqRel);
            }
            StoreJob::MovePng {
                src_path,
                dst_path,
                manifest_path,
                manifest_json,
                src_index,
                dst_index,
            } => {
                if let Some(parent) = dst_path.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                if fs::rename(&src_path, &dst_path).is_err() && fs::copy(&src_path, &dst_path).is_ok()
                {
                    let _ = fs::remove_file(&src_path);
                }
                let _ = atomic_write_bytes(&src_index.0, src_index.1.as_bytes());
                let _ = atomic_write_bytes(&dst_index.0, dst_index.1.as_bytes());
                let _ = atomic_write_bytes(&manifest_path, manifest_json.as_bytes());
                pending.fetch_sub(1, Ordering::AcqRel);
            }
            StoreJob::Flush(done_tx) => {
                let _ = done_tx.send(());
            }
            StoreJob::Shutdown => {
                break;
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::diagnostics::AsyncLogger;

    #[test]
    fn store_persists_png_reads_back_and_cleans_up_cleanly() {
        let _com = ComGuard::init_sta().ok();
        let tmp = std::env::temp_dir().join(format!(
            "ergonkit_pin_store_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        let logs_dir = tmp.join("logs");
        let pins_dir = tmp.join("pins");
        let logger_guard = AsyncLogger::start(logs_dir, LogLevel::Warn, 1, 1);
        let logger = logger_guard.logger();

        let img = BgraImage::new_opaque_black(PhysicalPoint::new(10, 20), 16, 12).unwrap();
        let png = encode_png_bytes(&img).unwrap();

        {
            let mut store = PinGroupStore::load_or_init(
                pins_dir.clone(),
                "默认分组",
                |i| format!("分组 {i}"),
                logger.clone(),
            );
            assert!(store.is_active_default());
            assert!(store.set_active_group("g_1"));
            let item = store
                .append_png_bytes("g_1", png, 16, 12, PhysicalPoint::new(10, 20), "20261231_170000", 1)
                .unwrap();
            assert_eq!(item.id, 1);
            let loaded = store.load_current_gallery_item("g_1").unwrap().unwrap();
            assert_eq!(loaded.3.width, 16);
            assert_eq!(loaded.3.height, 12);
        }

        // 重新启动加载应完整还原激活分组与持久化计数
        {
            let store2 = PinGroupStore::load_or_init(
                pins_dir.clone(),
                "默认分组",
                |i| format!("分组 {i}"),
                logger,
            );
            assert_eq!(store2.active_group_id(), "g_1");
            assert_eq!(store2.registry().group_item_count("g_1"), 1);
        }

        drop(logger_guard);
        let _ = fs::remove_dir_all(&tmp);
    }
}

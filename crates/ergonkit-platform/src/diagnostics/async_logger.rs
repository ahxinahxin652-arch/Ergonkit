//! 无锁有界异步日志管线与崩溃兜底记录器
//!
//! @description 使用有界通道 + 独立低优先级刷盘线程异步写入 .logs/ergonkit_YYYYMMDD.log（5 MB x 5 轮转），支持原子热切换日志级别与零阻塞丢弃计数
//! @author Ahxin
//! @date 2026-12-28

use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use ergonkit_core::common::{Clock, LogDomain, LogLevel, LogRecord};
use windows::Win32::System::Threading::{
    GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
};

use crate::win32::clock::SystemClock;

/// 有界日志通道容量（避免极端高频打点导致内存失控）
const LOG_CHANNEL_CAPACITY: usize = 2048;

/// 内存环形最近尾日志保留条数（供诊断快照与 Panic 崩溃报告附带上下文）
const RECENT_TAIL_CAPACITY: usize = 64;

/// 写盘后台线程指令（刻意保持 LogRecord 内联在栈上以实现 Hook/UI 热路径零堆分配）
#[allow(clippy::large_enum_variant)]
enum WriterCommand {
    Record(LogRecord),
    Flush,
    Shutdown,
}

/// 异步日志宿主（可 Clone 跨线程共享，绝不阻塞 Hook / UI 线程）
///
/// @description 内部封装有界 SyncSender、动态原子级别阈值与丢弃统计计数器
/// @author Ahxin
/// @date 2026-12-28
#[derive(Clone)]
pub struct AsyncLogger {
    sender: SyncSender<WriterCommand>,
    active_level: Arc<AtomicU8>,
    dropped_count: Arc<AtomicU64>,
    recent_tail: Arc<Mutex<VecDeque<String>>>,
    logs_dir: Arc<PathBuf>,
    clock: SystemClock,
}

/// 异步日志后台线程守卫（应用优雅退出时负责冲刷并等待写线程退出）
pub struct LoggerGuard {
    logger: AsyncLogger,
    handle: Option<JoinHandle<()>>,
}

impl LoggerGuard {
    pub fn logger(&self) -> AsyncLogger {
        self.logger.clone()
    }
}

impl Drop for LoggerGuard {
    fn drop(&mut self) {
        let _ = self.logger.sender.try_send(WriterCommand::Shutdown);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl AsyncLogger {
    /// 启动独立低优先级刷盘线程并返回日志器与生命周期守卫
    pub fn start(
        logs_dir: PathBuf,
        initial_level: LogLevel,
        max_file_size_mb: u32,
        max_rotations: u32,
    ) -> LoggerGuard {
        let _ = fs::create_dir_all(&logs_dir);
        let (sender, receiver) = mpsc::sync_channel::<WriterCommand>(LOG_CHANNEL_CAPACITY);
        let active_level = Arc::new(AtomicU8::new(initial_level as u8));
        let dropped_count = Arc::new(AtomicU64::new(0));
        let recent_tail = Arc::new(Mutex::new(VecDeque::with_capacity(RECENT_TAIL_CAPACITY)));
        let logs_dir_arc = Arc::new(logs_dir);

        let writer_dir = Arc::clone(&logs_dir_arc);
        let writer_tail = Arc::clone(&recent_tail);
        let max_bytes = u64::from(max_file_size_mb.max(1)) * 1024 * 1024;
        let max_rot = max_rotations.max(1);

        let handle = thread::Builder::new()
            .name(String::from("ergonkit-log-writer"))
            .spawn(move || {
                // SAFETY: 降低日志写盘线程优先级，确保绝不抢占 UI 或低级钩子线程 CPU
                unsafe {
                    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
                }
                run_writer_loop(receiver, &writer_dir, &writer_tail, max_bytes, max_rot);
            })
            .ok();

        let logger = Self {
            sender,
            active_level,
            dropped_count,
            recent_tail,
            logs_dir: logs_dir_arc,
            clock: SystemClock::new(),
        };
        LoggerGuard { logger, handle }
    }

    /// 原子热切换当前生效日志级别（无需重启）
    pub fn set_level(&self, level: LogLevel) {
        self.active_level.store(level as u8, Ordering::Relaxed);
    }

    /// 获取当前生效日志级别
    pub fn level(&self) -> LogLevel {
        LogLevel::from_u8(self.active_level.load(Ordering::Relaxed))
    }

    /// 获取因队列饱和而丢弃的日志条数
    pub fn dropped_count(&self) -> u64 {
        self.dropped_count.load(Ordering::Relaxed)
    }

    /// 获取日志目录路径
    pub fn logs_dir(&self) -> &Path {
        &self.logs_dir
    }

    /// 写入一条结构化日志（非阻塞、栈上定长构造）
    pub fn log(&self, level: LogLevel, domain: LogDomain, message: &str) {
        if (level as u8) < self.active_level.load(Ordering::Relaxed) {
            return;
        }
        // SAFETY: GetCurrentThreadId 仅读取当前线程 TEB 标量，零副作用
        let tid = unsafe { GetCurrentThreadId() };
        let record = LogRecord::new(self.clock.local_datetime(), level, tid, domain, message);
        match self.sender.try_send(WriterCommand::Record(record)) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                // 队列饱和时永不阻塞调用线程，优先丢弃并累加丢弃计数
                self.dropped_count.fetch_add(1, Ordering::Relaxed);
            }
            Err(TrySendError::Disconnected(_)) => {}
        }
    }

    /// 触发后台异步刷盘
    pub fn flush(&self) {
        let _ = self.sender.try_send(WriterCommand::Flush);
    }

    /// 拷贝最近内存态尾日志（仅用于诊断报告与 Panic 现场）
    pub fn recent_lines(&self) -> Vec<String> {
        match self.recent_tail.lock() {
            Ok(guard) => guard.iter().cloned().collect(),
            Err(_) => Vec::new(),
        }
    }

    /// Panic 紧急崩溃同步落盘（在解除全局低级钩子后立即调用）
    pub fn write_crash_report(&self, thread_name: &str, location: &str, payload: &str) -> PathBuf {
        let dt = self.clock.local_datetime();
        let file_name = format!("ergonkit_crash_{}.log", dt.format_file_stamp());
        let path = self.logs_dir.join(file_name);
        let mut content = String::with_capacity(1024);
        content.push_str("=== Ergonkit Unhandled Panic Crash Report ===\n");
        content.push_str(&format!("Time    : {}\n", dt.format_log_timestamp()));
        content.push_str(&format!("Thread  : {thread_name}\n"));
        content.push_str(&format!("Location: {location}\n"));
        content.push_str(&format!("Message : {payload}\n\n"));
        content.push_str("--- Recent Logs ---\n");
        for line in self.recent_lines() {
            content.push_str(&line);
            content.push('\n');
        }
        let _ = fs::write(&path, content.as_bytes());
        path
    }
}

fn run_writer_loop(
    receiver: mpsc::Receiver<WriterCommand>,
    logs_dir: &Path,
    recent_tail: &Mutex<VecDeque<String>>,
    max_file_bytes: u64,
    max_rotations: u32,
) {
    let mut current_date = String::new();
    let mut current_writer: Option<BufWriter<File>> = None;
    let mut current_size = 0u64;

    while let Ok(cmd) = receiver.recv() {
        match cmd {
            WriterCommand::Record(record) => {
                let date_key = record.timestamp.format_date_compact();
                if date_key != current_date || current_writer.is_none() {
                    if let Some(mut w) = current_writer.take() {
                        let _ = w.flush();
                    }
                    let path = logs_dir.join(format!("ergonkit_{date_key}.log"));
                    current_size = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                    current_writer = open_append_writer(&path);
                    current_date = date_key;
                }

                let line = record.format_line();
                if let Ok(mut tail) = recent_tail.lock() {
                    if tail.len() >= RECENT_TAIL_CAPACITY {
                        tail.pop_front();
                    }
                    tail.push_back(line.clone());
                }

                if let Some(writer) = current_writer.as_mut() {
                    let bytes_written = (line.len() + 2) as u64;
                    let _ = writer.write_all(line.as_bytes());
                    let _ = writer.write_all(b"\r\n");
                    current_size = current_size.saturating_add(bytes_written);

                    // 关键级别即时刷盘，确保异常退出前不丢关键记录
                    if !record.level.is_droppable() {
                        let _ = writer.flush();
                    }

                    if current_size >= max_file_bytes {
                        let _ = writer.flush();
                        drop(current_writer.take());
                        let base = logs_dir.join(format!("ergonkit_{current_date}.log"));
                        rotate_log_files(&base, max_rotations);
                        current_size = 0;
                        current_writer = open_append_writer(&base);
                    }
                }
            }
            WriterCommand::Flush => {
                if let Some(writer) = current_writer.as_mut() {
                    let _ = writer.flush();
                }
            }
            WriterCommand::Shutdown => {
                if let Some(mut writer) = current_writer.take() {
                    let _ = writer.flush();
                }
                break;
            }
        }
    }
}

fn open_append_writer(path: &Path) -> Option<BufWriter<File>> {
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .ok()
        .map(BufWriter::new)
}

fn rotate_log_files(base_path: &Path, max_rotations: u32) {
    let base_str = base_path.to_string_lossy();
    let oldest = PathBuf::from(format!("{base_str}.{max_rotations}"));
    let _ = fs::remove_file(&oldest);

    for idx in (1..max_rotations).rev() {
        let src = PathBuf::from(format!("{base_str}.{idx}"));
        let dst = PathBuf::from(format!("{base_str}.{}", idx + 1));
        if src.exists() {
            let _ = fs::rename(&src, &dst);
        }
    }
    if base_path.exists() {
        let first = PathBuf::from(format!("{base_str}.1"));
        let _ = fs::rename(base_path, &first);
    }
}

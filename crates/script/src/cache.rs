//! 制品缓存（M9-03.17）。
//!
//! 缓存键 = 源码摘要 + 前端与引擎版本 + ABI + 编译选项 + 目标架构/特性 + 映射
//! 摘要。四条硬规矩：
//!
//! 1. **只用本机受控目录里的生成物**——缓存目录由宿主给定，绝不读脚本目录、用户
//!    目录或网络上来的字节码；
//! 2. **临时写完校验再原子发布**——先写 `<key>.tmp`、校对摘要、`fsync`、再
//!    `rename`；半成品永远不是"存在的缓存项"；
//! 3. **并发同键只编译一次**——每个键使用独立文件锁，
//!    抢到后再查一遍缓存（别人可能刚编完）；
//! 4. **损坏、错平台、版本变化一律重编**——清单里的任何一项与请求键不符就重编，
//!    并覆盖旧条目；摘要不符的制品字节**绝不**交给引擎执行。

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use crate::abi::{ArtifactMeta, Code, LoadOptions, Phase, limits};
use crate::engine::{Compiled, Engine};
use crate::error::ScriptError;

/// 缓存键。每一项都参与摘要——少一项就会出现"换了版本还用旧制品"。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheKey {
    /// 源码摘要。
    pub source_digest: String,
    /// 编译选项摘要（含 ABI 与限额）。
    pub options_digest: String,
    /// 前端与引擎版本串。
    pub engine_version: String,
    /// ABI 版本。
    pub abi: u16,
    /// 目标架构与特性串。
    pub target: String,
    /// 映射摘要。
    pub mapping_digest: String,
}

impl CacheKey {
    /// 规范化文本：固定字段顺序，不含注释与空白差异。
    pub fn canonical(&self) -> String {
        format!(
            "abi={}\nengine_version={}\ntarget={}\nsource={}\noptions={}\nmapping={}\n",
            self.abi,
            self.engine_version,
            self.target,
            self.source_digest,
            self.options_digest,
            self.mapping_digest
        )
    }

    /// 键摘要（目录名）。
    pub fn digest(&self) -> String {
        sha256_hex(self.canonical().as_bytes())
    }
}

/// 制品缓存。
#[derive(Debug, Clone)]
pub struct ArtifactCache {
    dir: PathBuf,
}

/// 抢锁的等待上限。
const LOCK_WAIT: Duration = Duration::from_secs(10);

fn read_bounded(path: &Path, limit: usize) -> std::io::Result<Vec<u8>> {
    let file = File::open(path)?;
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "缓存文件超过上限",
        ));
    }
    Ok(bytes)
}

impl ArtifactCache {
    /// 打开（必要时创建）缓存目录。仅接受受控目录：绝对路径或明确给定的相对路径。
    pub fn open(dir: &Path) -> Result<Self, ScriptError> {
        fs::create_dir_all(dir).map_err(|error| {
            ScriptError::new(
                Phase::Load,
                Code::CacheCorrupt,
                format!("建不了缓存目录 {}：{error}", dir.display()),
            )
            .advice("检查 --state-dir 指向的目录是否可写")
        })?;
        Ok(Self {
            dir: dir.to_path_buf(),
        })
    }

    /// 缓存目录。
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// 查缓存。命中返回制品；清单不符或字节损坏按**未命中**处理，留给持锁写方覆盖。
    pub fn lookup(&self, key: &CacheKey) -> Option<Compiled> {
        let entry = self.entry_dir(key);
        let manifest = read_bounded(&entry.join("manifest"), limits::WIRE_MESSAGE_BYTES).ok()?;
        let meta = parse_manifest(std::str::from_utf8(&manifest).ok()?)?;
        if meta.meta.source_digest != key.source_digest
            || meta.meta.options_digest != key.options_digest
            || meta.meta.engine_version != key.engine_version
            || meta.meta.abi != key.abi
            || meta.meta.target != key.target
            || meta.mapping_digest != key.mapping_digest
        {
            // 版本/平台/映射不符：不是可复用的制品，重编。
            return None;
        }
        crate::engine::check_artifact_size(meta.meta.artifact_bytes).ok()?;
        let bytes = read_bounded(&entry.join("artifact.bin"), meta.meta.artifact_bytes).ok()?;
        if bytes.len() != meta.meta.artifact_bytes
            || sha256_hex(&bytes) != meta.meta.artifact_digest
        {
            // 字节与清单不符＝损坏或被人换过，绝不执行。
            return None;
        }
        Some(Compiled {
            meta: meta.meta,
            bytecode: bytes,
        })
    }

    /// 原子发布一个制品。
    pub fn store(&self, key: &CacheKey, compiled: &Compiled) -> Result<(), ScriptError> {
        let _guard = self.lock(key)?;
        self.publish(key, compiled)
    }

    fn publish(&self, key: &CacheKey, compiled: &Compiled) -> Result<(), ScriptError> {
        crate::engine::check_artifact_size(compiled.bytecode.len())?;
        if compiled.meta.artifact_bytes != compiled.bytecode.len() {
            return Err(ScriptError::new(
                Phase::Load,
                Code::CacheCorrupt,
                "制品长度与元信息不符",
            ));
        }
        let manifest = format_manifest(key, &compiled.meta);
        if manifest.len() > limits::WIRE_MESSAGE_BYTES {
            return Err(ScriptError::new(
                Phase::Load,
                Code::LimitsExceeded,
                "缓存清单超过上限",
            ));
        }
        let entry = self.entry_dir(key);
        fs::create_dir_all(&entry).map_err(|error| self.io_error(&entry, error))?;
        let staging = entry.join("artifact.tmp");
        {
            let mut file =
                File::create(&staging).map_err(|error| self.io_error(&staging, error))?;
            file.write_all(&compiled.bytecode)
                .map_err(|error| self.io_error(&staging, error))?;
            file.sync_all()
                .map_err(|error| self.io_error(&staging, error))?;
        }
        // 发布前复核摘要：写坏的字节不许进缓存。
        let staged = read_bounded(&staging, compiled.bytecode.len())
            .map_err(|error| self.io_error(&staging, error))?;
        if sha256_hex(&staged) != compiled.meta.artifact_digest {
            let _ = fs::remove_file(&staging);
            return Err(ScriptError::new(
                Phase::Load,
                Code::CacheCorrupt,
                "落盘后的制品摘要与元信息不符，已放弃该条目",
            ));
        }
        fs::rename(&staging, entry.join("artifact.bin"))
            .map_err(|error| self.io_error(&entry, error))?;
        let manifest_tmp = entry.join("manifest.tmp");
        {
            let mut file =
                File::create(&manifest_tmp).map_err(|error| self.io_error(&manifest_tmp, error))?;
            file.write_all(manifest.as_bytes())
                .map_err(|error| self.io_error(&manifest_tmp, error))?;
            file.sync_all()
                .map_err(|error| self.io_error(&manifest_tmp, error))?;
        }
        fs::rename(&manifest_tmp, entry.join("manifest"))
            .map_err(|error| self.io_error(&entry, error))?;
        Ok(())
    }

    /// 编译并缓存：命中直接返回，未命中先抢锁再查一次，最后才真编译。
    pub fn compile(
        &self,
        key: &CacheKey,
        source: &str,
        options: &LoadOptions,
        engine: &mut dyn Engine,
    ) -> Result<Compiled, ScriptError> {
        if let Some(hit) = self.lookup(key) {
            return Ok(hit);
        }
        let _guard = self.lock(key)?;
        if let Some(hit) = self.lookup(key) {
            return Ok(hit);
        }
        let compiled = engine.load(source, options)?;
        self.publish(key, &compiled)?;
        Ok(compiled)
    }

    fn entry_dir(&self, key: &CacheKey) -> PathBuf {
        self.dir.join(key.digest())
    }

    fn io_error(&self, path: &Path, error: std::io::Error) -> ScriptError {
        ScriptError::new(
            Phase::Load,
            Code::CacheCorrupt,
            format!("缓存写入失败 {}：{error}", path.display()),
        )
    }

    /// 锁文件在条目外保留，最后一个句柄关闭时由操作系统释放锁。
    /// 不按等待时间猜测持有者已经退出，也不删除其他进程正在打开的路径。
    fn lock(&self, key: &CacheKey) -> Result<File, ScriptError> {
        let path = self.entry_dir(key).with_extension("lock");
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|err| self.io_error(&path, err))?;
        let started = Instant::now();
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(file),
                Err(fs::TryLockError::WouldBlock) if started.elapsed() < LOCK_WAIT => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(fs::TryLockError::WouldBlock) => {
                    return Err(ScriptError::new(
                        Phase::Load,
                        Code::CacheCorrupt,
                        format!("等待缓存锁超时 {}", path.display()),
                    )
                    .advice("请检查同键编译任务是否仍在运行，稍后重试"));
                }
                Err(fs::TryLockError::Error(err)) => return Err(self.io_error(&path, err)),
            }
        }
    }
}

/// 清单解析结果：制品元信息加映射摘要。
struct ManifestEntry {
    meta: ArtifactMeta,
    mapping_digest: String,
}

fn format_manifest(key: &CacheKey, meta: &ArtifactMeta) -> String {
    format!(
        concat!(
            "cache_format=1\n",
            "engine={}\n",
            "engine_version={}\n",
            "target={}\n",
            "abi={}\n",
            "source_digest={}\n",
            "options_digest={}\n",
            "artifact_digest={}\n",
            "artifact_bytes={}\n",
            "mapping_digest={}\n"
        ),
        meta.engine,
        meta.engine_version,
        meta.target,
        meta.abi,
        meta.source_digest,
        meta.options_digest,
        meta.artifact_digest,
        meta.artifact_bytes,
        key.mapping_digest
    )
}

fn parse_manifest(text: &str) -> Option<ManifestEntry> {
    let mut fields = std::collections::BTreeMap::new();
    for line in text.lines() {
        let (key, value) = line.split_once('=')?;
        fields.insert(key.to_owned(), value.to_owned());
    }
    if fields.get("cache_format")? != "1" {
        return None;
    }
    let number = |name: &str| fields.get(name).and_then(|v| v.parse::<u64>().ok());
    let meta = ArtifactMeta {
        engine: fields.get("engine")?.clone(),
        engine_version: fields.get("engine_version")?.clone(),
        target: fields.get("target")?.clone(),
        abi: u16::try_from(number("abi")?).ok()?,
        source_digest: fields.get("source_digest")?.clone(),
        options_digest: fields.get("options_digest")?.clone(),
        artifact_digest: fields.get("artifact_digest")?.clone(),
        artifact_bytes: usize::try_from(number("artifact_bytes")?).ok()?,
    };
    Some(ManifestEntry {
        meta,
        mapping_digest: fields.get("mapping_digest")?.clone(),
    })
}

/// 小写十六进制 SHA-256（缓存键与清单校验的唯一算法）。
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// 建一个受控临时目录（测试与示例用；不引第三方依赖）。
///
/// 返回的目录已存在，名字带进程号与纳秒，调用方负责删。
pub fn scratch_dir(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "openape-script-{tag}-{}-{nanos}",
        std::process::id()
    ));
    let _ = fs::create_dir_all(&dir);
    dir
}

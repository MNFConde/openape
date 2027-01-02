//! 同一缓存键的元数据与制品必须一致。
#![allow(clippy::expect_used)]
use openape_script::{cache::scratch_dir, engine::lua::LuaEngine, *};
use std::fs;
use std::path::PathBuf;

struct Cleanup(PathBuf);
impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
#[test]
fn a_single_inconsistent_manifest_field_invalidates_the_entry() {
    let root = scratch_dir("manifest-check");
    let _cleanup = Cleanup(root.clone());
    let dir = root.join("fresh");
    fs::create_dir(&dir).expect("独立缓存");
    let cache = ArtifactCache::open(&dir).expect("缓存");
    let source = "function init() return {} end function step() return {},{} end";
    let mut lua = LuaEngine::new();
    let c = lua.load(source, &LoadOptions::default()).expect("编译");
    let m = &c.meta;
    let key = CacheKey {
        source_digest: m.source_digest.clone(),
        options_digest: m.options_digest.clone(),
        engine_version: m.engine_version.clone(),
        abi: m.abi,
        target: m.target.clone(),
        mapping_digest: "mapping".into(),
    };
    cache.store(&key, &c).expect("发布");
    let entry = cache.dir().join(key.digest());
    let path = entry.join("manifest");
    let original = fs::read_to_string(&path).expect("清单");
    for field in [
        "cache_format",
        "source_digest",
        "options_digest",
        "engine_version",
        "abi",
        "target",
        "mapping_digest",
        "artifact_bytes",
        "artifact_digest",
    ] {
        let prefix = format!("{field}=");
        let mut bad = String::new();
        for line in original.lines() {
            if let Some(value) = line.strip_prefix(&prefix) {
                bad.push_str(&prefix);
                bad.push(if value == "0" { '1' } else { '0' });
            } else {
                bad.push_str(line);
            }
            bad.push('\n');
        }
        fs::write(&path, bad).expect("单字段偏差");
        assert!(cache.lookup(&key).is_none(), "{field}");
    }
    fs::write(&path, original).expect("还原");
    assert_eq!(cache.lookup(&key), Some(c.clone()));
    let mut bytes = c.bytecode.clone();
    bytes[0] ^= 1;
    fs::write(entry.join("artifact.bin"), bytes).expect("等长损坏");
    assert!(cache.lookup(&key).is_none());
    let lock = entry.with_extension("lock");
    fs::write(&lock, b"owner").expect("锁文件");
    let rebuilt = cache
        .compile(&key, source, &LoadOptions::default(), &mut lua)
        .expect("重新编译");
    assert_eq!(cache.lookup(&key), Some(rebuilt));
    assert_eq!(fs::read(lock).expect("锁文件未截断"), b"owner");
}

#[test]
fn cache_rejects_oversized_artifacts_without_replacing_the_valid_entry() {
    use openape_script::{abi::limits, cache::sha256_hex};
    let root = scratch_dir("artifact-limit");
    let _cleanup = Cleanup(root.clone());
    let cache = ArtifactCache::open(&root).expect("缓存");
    let mut artifact = LuaEngine::new()
        .load(
            "function init() return {} end function step() return {},{} end",
            &LoadOptions::default(),
        )
        .expect("编译");
    let key = CacheKey {
        source_digest: artifact.meta.source_digest.clone(),
        options_digest: artifact.meta.options_digest.clone(),
        engine_version: artifact.meta.engine_version.clone(),
        abi: artifact.meta.abi,
        target: artifact.meta.target.clone(),
        mapping_digest: "mapping".into(),
    };
    artifact.bytecode.resize(limits::WIRE_MESSAGE_BYTES, 0);
    artifact.meta.artifact_bytes = artifact.bytecode.len();
    artifact.meta.artifact_digest = sha256_hex(&artifact.bytecode);
    cache.store(&key, &artifact).expect("恰好达到上限");
    let entry = root.join(key.digest());
    let manifest = entry.join("manifest");
    let saved = fs::read_to_string(&manifest).expect("清单");
    let digest = artifact.meta.artifact_digest.clone();
    artifact.bytecode.push(0);
    artifact.meta.artifact_bytes += 1;
    artifact.meta.artifact_digest = sha256_hex(&artifact.bytecode);
    let error = cache.store(&key, &artifact).expect_err("超限不得覆盖");
    assert_eq!(error.code(), Code::LimitsExceeded);
    assert_eq!(
        cache.lookup(&key).expect("旧条目可用").meta.artifact_digest,
        digest
    );

    // 模拟旧版本留下的超限缓存，摘要与声明长度均正确。
    let oversized = saved
        .replace(&digest, &artifact.meta.artifact_digest)
        .replace(
            &format!("artifact_bytes={}", limits::WIRE_MESSAGE_BYTES),
            &format!("artifact_bytes={}", artifact.meta.artifact_bytes),
        );
    fs::write(entry.join("artifact.bin"), &artifact.bytecode).expect("超限制品");
    fs::write(manifest, oversized).expect("对应清单");
    assert!(cache.lookup(&key).is_none());
}

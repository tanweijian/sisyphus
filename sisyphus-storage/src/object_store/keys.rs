//! Infrastructure-only key for S3 connection probes.

/// 拼接根前缀与后续段（前缀可空；段内不应再含首尾 `/`）。
pub fn join_key(prefix: &str, parts: &[&str]) -> String {
    let mut segs: Vec<&str> = Vec::new();
    let prefix = prefix.trim().trim_matches('/');
    if !prefix.is_empty() {
        segs.push(prefix);
    }
    segs.extend(parts.iter().copied().filter(|p| !p.is_empty()));
    segs.join("/")
}

/// 连接自检探针对象键（不与日志前缀重叠）。
pub fn probe_key(prefix: &str, probe_id: &str, name: &str) -> String {
    join_key(prefix, &[".sisyphus-probe", probe_id, name])
}

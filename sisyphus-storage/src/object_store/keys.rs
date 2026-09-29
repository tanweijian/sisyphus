//! 日志临时/最终键的过渡实现；随日志业务迁移移出。

/// 对象类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectClass {
    /// 日志归档。
    Logs,
}

impl ObjectClass {
    fn dir(self) -> &'static str {
        match self {
            Self::Logs => "logs",
        }
    }
}

/// 对象生命周期阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectPhase {
    /// 临时对象（可签发写权限）。
    Temporary,
    /// 最终对象（从不签发 PUT）。
    Final,
}

impl ObjectPhase {
    fn dir(self) -> &'static str {
        match self {
            Self::Temporary => "tmp",
            Self::Final => "final",
        }
    }
}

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

/// 日志对象键。
pub fn object_key(prefix: &str, class: ObjectClass, phase: ObjectPhase, name: &str) -> String {
    join_key(prefix, &[class.dir(), phase.dir(), name])
}

/// 连接自检探针对象键（不与日志前缀重叠）。
pub fn probe_key(prefix: &str, probe_id: &str, name: &str) -> String {
    join_key(prefix, &[".sisyphus-probe", probe_id, name])
}

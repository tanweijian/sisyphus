//! 项目元数据 repo（票 B2a-T4；CONTEXT.md「项目」词条）。
//!
//! 项目元数据读写：list / create / get / update；删除及其级联语义
//! （pipeline 删除对构建历史的影响）由删除 repo 单独承载。

use crate::database::StoreError;

/// 项目绑定的仓库类型（git/svn，或不绑定 SCM 的空工作区）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScmType {
    /// git 仓库（默认分支可空）。
    Git,
    /// svn 仓库（URL 即唯一监控对象）。
    Svn,
    /// 不绑定版本管理器的空工作区项目。
    None,
}

impl ScmType {
    /// 落库文本（schema CHECK 约束的取值域）。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Git => "git",
            Self::Svn => "svn",
            Self::None => "none",
        }
    }

    /// 从落库文本解析（schema 已约束取值域，未知值视为库损坏）。
    pub fn parse(s: &str) -> Result<Self, StoreError> {
        match s {
            "git" => Ok(Self::Git),
            "svn" => Ok(Self::Svn),
            "none" => Ok(Self::None),
            other => Err(StoreError::Db(sqlx::Error::ColumnDecode {
                index: "scm_type".into(),
                source: format!("未知 scm_type：{other}").into(),
            })),
        }
    }
}

/// 新建项目输入（字段校验在 API 层，这里只管落库语义）。
#[derive(Debug, Clone)]
pub struct NewProject {
    /// 项目名（唯一键）。
    pub name: String,
    /// 仓库类型。
    pub scm_type: ScmType,
    /// 仓库 URL。
    pub scm_url: String,
    /// git 默认分支（可空；svn 不适用）。
    pub default_branch: Option<String>,
}

/// 项目设置 PATCH 输入。`default_branch: None` 表示字段缺省不变，
/// `Some(None)` 表示显式清除；`scm_url` 仅支持非空替换。
#[derive(Debug, Clone)]
pub struct UpdateProject {
    /// 新仓库 URL；`None` 表示缺省不变。
    pub scm_url: Option<String>,
    /// 默认分支三态值：缺省不变、`Some(None)` 清除、`Some(Some(v))` 替换。
    pub default_branch: Option<Option<String>>,
}

/// 项目行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Project {
    /// 行 id。
    pub id: i64,
    /// 项目名（唯一）。
    pub name: String,
    /// 仓库类型。
    pub scm_type: ScmType,
    /// 仓库 URL。
    pub scm_url: String,
    /// git 默认分支（可空；svn 不适用）。
    pub default_branch: Option<String>,
    /// 创建时间（Unix 毫秒）。
    pub created_at: i64,
    /// 最后更新时间（Unix 毫秒）。
    pub updated_at: i64,
    /// 项目下的流水线定义数量。
    pub pipeline_count: i64,
}

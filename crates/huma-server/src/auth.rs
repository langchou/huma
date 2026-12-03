//! Enterprise Authentication & Role-Based Access Control (RBAC).
//!
//! Maps Bearer tokens / API keys (hashed via SHA-256 at rest) to tenant-scoped
//! [`Principal`] identities with org-level roles and per-project role grants.

use crate::error::{ServerError, ServerResult};
use axum::http::HeaderMap;
use huma_core::ids::OrgId;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

/// Wildcard project identifier granting a role across all projects within an organization.
pub const ALL_PROJECTS_WILDCARD: &str = "*";

/// RBAC roles supported by `huma-server`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    OrgAdmin,
    ProjectWriter,
    ProjectReader,
    Auditor,
}

impl Role {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OrgAdmin => "org_admin",
            Self::ProjectWriter => "project_writer",
            Self::ProjectReader => "project_reader",
            Self::Auditor => "auditor",
        }
    }

    pub const fn allows_read(self) -> bool {
        matches!(
            self,
            Self::OrgAdmin | Self::ProjectWriter | Self::ProjectReader | Self::Auditor
        )
    }

    pub const fn allows_write(self) -> bool {
        matches!(self, Self::OrgAdmin | Self::ProjectWriter)
    }

    pub const fn allows_admin(self) -> bool {
        matches!(self, Self::OrgAdmin)
    }

    pub const fn allows_audit_read(self) -> bool {
        matches!(self, Self::OrgAdmin | Self::Auditor)
    }
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Role {
    type Err = ServerError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim() {
            "org_admin" | "OrgAdmin" => Ok(Self::OrgAdmin),
            "project_writer" | "ProjectWriter" => Ok(Self::ProjectWriter),
            "project_reader" | "ProjectReader" => Ok(Self::ProjectReader),
            "auditor" | "Auditor" => Ok(Self::Auditor),
            other => Err(ServerError::BadRequest(format!("unknown RBAC role: '{other}'"))),
        }
    }
}

/// Effective set of projects accessible by a [`Principal`] inside its own organization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectScope {
    /// Principal has org-wide access (e.g., `OrgAdmin`, `Auditor` for reads, or wildcard `"*"` grant).
    AllInOrg,
    /// Principal may only access these explicit project IDs inside its org.
    Specific(Vec<String>),
}

impl ProjectScope {
    /// Returns `true` if `project_id` is authorized under this scope.
    pub fn allows(&self, project_id: &str) -> bool {
        match self {
            Self::AllInOrg => true,
            Self::Specific(list) => list.iter().any(|p| p == project_id),
        }
    }

    /// Returns `true` if this scope grants access to zero projects.
    pub fn is_empty(&self) -> bool {
        matches!(self, Self::Specific(list) if list.is_empty())
    }
}

/// Authenticated enterprise caller resolved from a Bearer token or API key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Principal {
    pub actor_id: String,
    pub org_id: OrgId,
    pub roles: Vec<Role>,
    /// Per-project role grants (`project_id` or `"*"` -> granted roles).
    pub project_grants: BTreeMap<String, Vec<Role>>,
}

impl Principal {
    /// Returns `true` if the caller holds the `OrgAdmin` role within its organization.
    pub fn is_org_admin(&self) -> bool {
        self.roles.iter().any(|r| r.allows_admin())
    }

    /// Returns `true` if the caller can read the verifiable enterprise audit log.
    pub fn can_read_audit(&self) -> bool {
        self.roles.iter().any(|r| r.allows_audit_read())
    }

    /// Returns `true` if the caller has read permission on `project_id` within `self.org_id`.
    pub fn can_read_project(&self, project_id: &str) -> bool {
        if self.roles.iter().any(|r| r.allows_admin() || r.allows_audit_read()) {
            return true;
        }
        if let Some(wild) = self.project_grants.get(ALL_PROJECTS_WILDCARD) {
            if wild.iter().any(|r| r.allows_read()) {
                return true;
            }
        }
        if let Some(grants) = self.project_grants.get(project_id) {
            if grants.iter().any(|r| r.allows_read()) {
                return true;
            }
        }
        // If no project grants are scoped, org-level ProjectReader/ProjectWriter only applies
        // if explicit wildcard grant was issued; never grant implicit all-project access to
        // scoped roles without a grant!
        false
    }

    /// Returns `true` if the caller has write permission on `project_id` within `self.org_id`.
    pub fn can_write_project(&self, project_id: &str) -> bool {
        if self.is_org_admin() {
            return true;
        }
        if let Some(wild) = self.project_grants.get(ALL_PROJECTS_WILDCARD) {
            if wild.iter().any(|r| r.allows_write()) {
                return true;
            }
        }
        if let Some(grants) = self.project_grants.get(project_id) {
            if grants.iter().any(|r| r.allows_write()) {
                return true;
            }
        }
        false
    }

    /// Computes the set of projects readable by this principal within `self.org_id`.
    pub fn readable_projects(&self) -> ProjectScope {
        if self.roles.iter().any(|r| r.allows_admin() || r.allows_audit_read()) {
            return ProjectScope::AllInOrg;
        }
        if let Some(wild) = self.project_grants.get(ALL_PROJECTS_WILDCARD) {
            if wild.iter().any(|r| r.allows_read()) {
                return ProjectScope::AllInOrg;
            }
        }
        let allowed: Vec<String> = self
            .project_grants
            .iter()
            .filter(|(pid, roles)| {
                pid.as_str() != ALL_PROJECTS_WILDCARD && roles.iter().any(|r| r.allows_read())
            })
            .map(|(pid, _)| pid.clone())
            .collect();
        ProjectScope::Specific(allowed)
    }

    /// Computes the set of projects writable by this principal within `self.org_id`.
    pub fn project_write_scope(&self) -> ProjectScope {
        if self.is_org_admin() {
            return ProjectScope::AllInOrg;
        }
        if let Some(wild) = self.project_grants.get(ALL_PROJECTS_WILDCARD) {
            if wild.iter().any(|r| r.allows_write()) {
                return ProjectScope::AllInOrg;
            }
        }
        let allowed: Vec<String> = self
            .project_grants
            .iter()
            .filter(|(pid, roles)| {
                pid.as_str() != ALL_PROJECTS_WILDCARD && roles.iter().any(|r| r.allows_write())
            })
            .map(|(pid, _)| pid.clone())
            .collect();
        ProjectScope::Specific(allowed)
    }

    /// Enforces strict tenant isolation (`org_id` must match caller's org).
    pub fn require_org(&self, requested_org: &OrgId) -> ServerResult<()> {
        if requested_org != &self.org_id {
            return Err(ServerError::Forbidden(format!(
                "tenant isolation violation: actor '{}' in org '{}' cannot access org '{}'",
                self.actor_id, self.org_id, requested_org
            )));
        }
        Ok(())
    }

    /// Enforces `OrgAdmin` permission.
    pub fn require_org_admin(&self) -> ServerResult<()> {
        if !self.is_org_admin() {
            return Err(ServerError::Forbidden(format!(
                "actor '{}' lacks org_admin permission in org '{}'",
                self.actor_id, self.org_id
            )));
        }
        Ok(())
    }

    /// Enforces audit-log read permission (`OrgAdmin` or `Auditor`).
    pub fn require_audit_read(&self) -> ServerResult<()> {
        if !self.can_read_audit() {
            return Err(ServerError::Forbidden(format!(
                "actor '{}' lacks auditor or org_admin permission in org '{}'",
                self.actor_id, self.org_id
            )));
        }
        Ok(())
    }

    /// Enforces read permission on `project_id`.
    pub fn require_project_read(&self, project_id: &str) -> ServerResult<()> {
        if !self.can_read_project(project_id) {
            return Err(ServerError::Forbidden(format!(
                "actor '{}' lacks read permission for project '{}' in org '{}'",
                self.actor_id, project_id, self.org_id
            )));
        }
        Ok(())
    }

    /// Enforces write permission on `project_id`.
    pub fn require_project_write(&self, project_id: &str) -> ServerResult<()> {
        if !self.can_write_project(project_id) {
            return Err(ServerError::Forbidden(format!(
                "actor '{}' lacks write permission for project '{}' in org '{}'",
                self.actor_id, project_id, self.org_id
            )));
        }
        Ok(())
    }
}

/// Persisted token record (stores only the SHA-256 hash of the raw Bearer token).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenRecord {
    pub token_hash: String,
    pub actor_id: String,
    pub org_id: OrgId,
    pub roles: Vec<Role>,
    pub revoked: bool,
    pub created_at: String,
    pub revoked_at: Option<String>,
}

/// Persisted per-project RBAC grant record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RbacGrantRecord {
    pub org_id: OrgId,
    pub actor_id: String,
    pub project_id: String,
    pub role: Role,
    pub revoked: bool,
    pub granted_by: String,
    pub created_at: String,
    pub revoked_at: Option<String>,
}

/// Computes the domain-separated SHA-256 hash of a raw Bearer token / API key.
pub fn hash_bearer_token(raw_token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"huma:server-token:v2\0");
    hasher.update(raw_token.as_bytes());
    hex::encode(hasher.finalize())
}

/// Extracts the raw Bearer token from `Authorization: Bearer <token>` or `X-API-Key: <token>`.
pub fn extract_bearer_token(headers: &HeaderMap) -> ServerResult<String> {
    if let Some(auth_val) = headers.get(axum::http::header::AUTHORIZATION) {
        let raw = auth_val.to_str().map_err(|_| {
            ServerError::Unauthorized("Authorization header contains non-UTF-8 bytes".to_string())
        })?;
        let trimmed = raw.trim();
        if let Some(tok) = trimmed
            .strip_prefix("Bearer ")
            .or_else(|| trimmed.strip_prefix("bearer "))
        {
            let tok = tok.trim();
            if !tok.is_empty() {
                return Ok(tok.to_string());
            }
        }
        return Err(ServerError::Unauthorized(
            "Authorization header must use 'Bearer <token>' format".to_string(),
        ));
    }

    if let Some(api_key) = headers.get("x-api-key") {
        let tok = api_key
            .to_str()
            .map_err(|_| ServerError::Unauthorized("X-API-Key header invalid".to_string()))?
            .trim();
        if !tok.is_empty() {
            return Ok(tok.to_string());
        }
    }

    Err(ServerError::Unauthorized(
        "missing Authorization Bearer token".to_string(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rbac_principal_enforces_project_and_role_boundaries() {
        let mut grants = BTreeMap::new();
        grants.insert("proj-a".to_string(), vec![Role::ProjectReader]);
        grants.insert("proj-b".to_string(), vec![Role::ProjectWriter]);

        let p = Principal {
            actor_id: "bob".to_string(),
            org_id: OrgId::new("tenant-a").unwrap(),
            roles: vec![Role::ProjectReader, Role::ProjectWriter],
            project_grants: grants,
        };

        assert!(!p.is_org_admin());
        assert!(!p.can_read_audit());
        assert!(p.can_read_project("proj-a"));
        assert!(!p.can_write_project("proj-a"));
        assert!(p.can_read_project("proj-b"));
        assert!(p.can_write_project("proj-b"));
        assert!(!p.can_read_project("proj-c"));
        assert!(!p.can_write_project("proj-c"));

        assert!(p.require_org(&OrgId::new("tenant-a").unwrap()).is_ok());
        assert!(p.require_org(&OrgId::new("tenant-b").unwrap()).is_err());
    }
}

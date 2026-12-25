use axum::{extract::{Path, Query, State}, http::StatusCode, Json};
use serde::Deserialize;
use std::sync::Arc;
use uuid::Uuid;

use logisticos_auth::middleware::AuthClaims;
use logisticos_errors::AppError;

use crate::{
    api::http::AppState,
    domain::{
        entities::{platform_role_for, NewPartnerMembership, PartnerMembership, MEMBERSHIP_ROLES},
        repositories::{Reactivation, UpsertOutcome},
    },
};

#[derive(Debug, Deserialize)]
pub struct UpsertPartnerMembershipRequest {
    pub tenant_id:  Uuid,
    pub user_id:    Uuid,
    pub carrier_id: Uuid,
    pub role:       String,
    /// Bring a removed member of this partner back.
    #[serde(default)]
    pub reactivate: bool,
}

fn validate_role(role: &str) -> Result<(), AppError> {
    if MEMBERSHIP_ROLES.contains(&role) {
        Ok(())
    } else {
        Err(AppError::Validation(format!(
            "role must be one of {}", MEMBERSHIP_ROLES.join(", ")
        )))
    }
}

/// Platform roles a partner-scoped user may hold. A membership binds the token
/// to one partner's rows; on an admin, ops or finance user that would either
/// silently narrow a tenant operator or, worse, be the wrong account entirely.
const SCOPABLE_PLATFORM_ROLES: &[&str] = &["partner", "store_manager", "store_clerk", "driver"];

fn ensure_scopable(roles: &[String]) -> Result<(), AppError> {
    match roles.iter().find(|r| !SCOPABLE_PLATFORM_ROLES.contains(&r.as_str())) {
        None => Ok(()),
        Some(r) => Err(AppError::Conflict(format!(
            "this user holds the '{r}' role and cannot be partner-scoped; only users whose roles are within {} can",
            SCOPABLE_PLATFORM_ROLES.join(", ")
        ))),
    }
}

fn holds_role_for(membership_role: &str, roles: &[String]) -> bool {
    roles.iter().any(|r| r == platform_role_for(membership_role))
}

fn ensure_membership_role(membership_role: &str, roles: &[String]) -> Result<(), AppError> {
    if holds_role_for(membership_role, roles) {
        Ok(())
    } else {
        Err(lacks_role(membership_role))
    }
}

fn lacks_role(membership_role: &str) -> AppError {
    AppError::Conflict(format!(
        "this user does not hold the {} role and cannot be linked as {membership_role}",
        platform_role_for(membership_role)
    ))
}

fn reactivated(result: Reactivation, role: &str) -> Result<Option<PartnerMembership>, AppError> {
    match result {
        Reactivation::NotSuspended => Ok(None),
        Reactivation::Active(m) => Ok(Some(m)),
        Reactivation::ConflictsWith(c) => outcome_to_result(UpsertOutcome::ConflictsWith(c)).map(Some),
        Reactivation::LacksRole => Err(lacks_role(role)),
        Reactivation::MixedRoles => Err(AppError::Conflict(
            "a MicroHub role cannot be combined with this user's other roles".into(),
        )),
        Reactivation::EmailTaken => Err(AppError::Conflict(
            "another account uses this user's email address, so a MicroHub role cannot be given back".into(),
        )),
    }
}

/// A suspended row is a conflict, not a success: the caller asked for an active
/// membership and must not believe it got one.
fn outcome_to_result(outcome: UpsertOutcome) -> Result<PartnerMembership, AppError> {
    match outcome {
        UpsertOutcome::Active(m) => Ok(m),
        UpsertOutcome::Suspended(_) => Err(AppError::Conflict(
            "this user's membership for that partner is suspended; reactivate it deliberately".into(),
        )),
        UpsertOutcome::ConflictsWith(_) => Err(AppError::Conflict(
            "this user already acts for a different partner".into(),
        )),
    }
}

/// `GET /v1/partner-memberships/me`: the partner the caller acts for.
pub async fn get_my(
    AuthClaims(claims): AuthClaims,
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, AppError> {
    let membership = state
        .partner_membership_repo
        .find_active(claims.tenant_id, claims.user_id)
        .await
        .map_err(AppError::Internal)?
        .ok_or(AppError::NotFound { resource: "PartnerMembership", id: claims.user_id.to_string() })?;
    Ok(Json(serde_json::json!({ "data": membership })))
}

#[derive(Debug, Deserialize)]
pub struct TenantQuery {
    pub tenant_id: Uuid,
}

/// `GET /v1/internal/partner-memberships/:user_id?tenant_id=`: the user's
/// membership as it stands, suspended ones included. Never writes, so asking
/// cannot give a removed person their access back.
///
/// `user_active` is true only if the account is active and still holds the
/// platform role the membership stands for: a manager whose role was revoked no
/// longer counts.
pub async fn get_internal(
    State(state): State<Arc<AppState>>,
    Path(user_id): Path<Uuid>,
    Query(q): Query<TenantQuery>,
) -> Result<Json<serde_json::Value>, AppError> {
    let membership = state
        .partner_membership_repo
        .current(q.tenant_id, user_id)
        .await
        .map_err(AppError::Internal)?
        .ok_or(AppError::NotFound { resource: "PartnerMembership", id: user_id.to_string() })?;
    let user_active = state
        .tenant_service
        .user_repo_ref()
        .find_by_id(&logisticos_types::UserId::from_uuid(user_id))
        .await
        .map_err(AppError::Internal)?
        .is_some_and(|u| {
            u.tenant_id.inner() == q.tenant_id && u.is_active && holds_role_for(&membership.role, &u.roles)
        });
    Ok(Json(serde_json::json!({ "data": {
        "carrier_id": membership.carrier_id,
        "role": membership.role,
        "status": membership.status,
        "user_active": user_active,
    } })))
}

#[derive(Debug, Deserialize)]
pub struct RemoveQuery {
    pub tenant_id:  Uuid,
    pub carrier_id: Uuid,
}

/// `DELETE /v1/internal/partner-memberships/:user_id?tenant_id=&carrier_id=`:
/// remove a store member. Safe to repeat.
pub async fn remove_internal(
    State(state): State<Arc<AppState>>,
    Path(user_id): Path<Uuid>,
    Query(q): Query<RemoveQuery>,
) -> Result<StatusCode, AppError> {
    let found = state
        .partner_membership_repo
        .remove_member(q.tenant_id, user_id, q.carrier_id)
        .await
        .map_err(AppError::Internal)?;
    if !found {
        return Err(AppError::NotFound { resource: "PartnerMembership", id: user_id.to_string() });
    }
    tracing::info!(tenant_id = %q.tenant_id, user_id = %user_id, carrier_id = %q.carrier_id, "partner membership removed");
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /v1/internal/partner-memberships`: create a membership. Mesh-internal,
/// guarded by the internal secret and blocked at the gateway. Idempotent on
/// `(tenant_id, user_id, carrier_id)`.
///
/// Identity validates the role label and that the user exists in the tenant,
/// holds only partner-scopable roles and holds the platform role the label
/// stands for. It cannot read the carrier database, so
/// that `carrier_id` belongs to `tenant_id` is the mesh caller's responsibility.
pub async fn upsert_internal(
    State(state): State<Arc<AppState>>,
    Json(req): Json<UpsertPartnerMembershipRequest>,
) -> Result<Json<serde_json::Value>, AppError> {
    validate_role(&req.role)?;
    let roles_now = || async {
        let roles = state
            .auth_service
            .roles_in_tenant(req.tenant_id, req.user_id)
            .await?
            .ok_or(AppError::NotFound { resource: "User", id: req.user_id.to_string() })?;
        ensure_scopable(&roles)?;
        Ok::<_, AppError>(roles)
    };
    let new = NewPartnerMembership {
        tenant_id: req.tenant_id,
        user_id: req.user_id,
        carrier_id: req.carrier_id,
        role: req.role.clone(),
    };
    let mut roles = roles_now().await?;
    let mut back = None;
    if req.reactivate {
        let found = state.partner_membership_repo.reactivate(&new).await.map_err(AppError::Internal)?;
        back = reactivated(found, &new.role)?;
        // Another request may have just given the role back.
        roles = roles_now().await?;
    }
    let membership = match back {
        Some(m) => m,
        None => {
            ensure_membership_role(&new.role, &roles)?;
            let outcome = state
                .partner_membership_repo
                .upsert_active(&new)
                .await
                .map_err(AppError::Internal)?;
            outcome_to_result(outcome)?
        }
    };
    tracing::info!(
        tenant_id = %membership.tenant_id, user_id = %membership.user_id,
        carrier_id = %membership.carrier_id, "partner membership active"
    );
    Ok(Json(serde_json::json!({ "data": membership })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{entities::PartnerMembership, repositories::UpsertOutcome};
    use chrono::Utc;
    use logisticos_errors::AppError;
    use uuid::Uuid;

    fn membership(status: &str) -> PartnerMembership {
        PartnerMembership {
            id: Uuid::new_v4(), tenant_id: Uuid::new_v4(), user_id: Uuid::new_v4(),
            carrier_id: Uuid::new_v4(), role: "store_manager".into(),
            status: status.into(), created_at: Utc::now(),
        }
    }

    #[test]
    fn known_membership_roles_are_accepted() {
        for role in ["partner", "store_manager", "store_clerk", "store_rider"] {
            assert!(validate_role(role).is_ok(), "{role}");
        }
    }

    #[test]
    fn a_platform_role_is_not_a_membership_role() {
        for role in ["admin", "tenant_admin", "dispatcher", "driver", "", "STORE_MANAGER"] {
            assert!(matches!(validate_role(role), Err(AppError::Validation(_))), "{role:?}");
        }
    }

    #[test]
    fn membership_for_an_admin_user_is_refused() {
        for roles in [vec!["admin"], vec!["driver", "tenant_admin"], vec!["finance"], vec!["dispatcher"]] {
            let roles: Vec<String> = roles.into_iter().map(String::from).collect();
            let err = ensure_scopable(&roles).unwrap_err();
            assert!(matches!(err, AppError::Conflict(ref m) if m.contains("cannot be partner-scoped")), "{roles:?}: {err:?}");
        }
    }

    #[test]
    fn partner_and_rider_users_can_be_scoped() {
        for roles in [vec!["partner"], vec!["store_manager"], vec!["store_clerk"], vec!["driver"], vec!["driver", "store_clerk"]] {
            let roles: Vec<String> = roles.into_iter().map(String::from).collect();
            assert!(ensure_scopable(&roles).is_ok(), "{roles:?}");
        }
    }

    #[test]
    fn an_active_membership_is_returned() {
        let m = membership("active");
        assert_eq!(outcome_to_result(UpsertOutcome::Active(m.clone())).unwrap(), m);
    }

    #[test]
    fn a_suspended_membership_is_a_conflict_not_a_success() {
        let err = outcome_to_result(UpsertOutcome::Suspended(membership("suspended"))).unwrap_err();
        assert!(matches!(err, AppError::Conflict(ref m) if m.contains("suspended")), "{err:?}");
    }

    #[test]
    fn another_partner_is_a_conflict() {
        let err = outcome_to_result(UpsertOutcome::ConflictsWith(Uuid::new_v4())).unwrap_err();
        assert!(matches!(err, AppError::Conflict(_)), "{err:?}");
    }
}

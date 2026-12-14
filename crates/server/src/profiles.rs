//! Access profiles API: what a share can grant. Everyone signed in reads them (to choose
//! one when sharing); system admins create, change and delete them. The four built-in ones
//! (full control, view only, files only, terminal only) cannot change.
//!
//! Changing a profile changes the access of everyone it is granted to: whoever loses
//! something gets a revocation, which ends their session.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use rdesk_proto::api::{Profile, SetProfile};

use crate::api::{Admin, Authed, Error};
use crate::state::Shared;

fn bad(e: anyhow::Error) -> Error {
    Error(StatusCode::BAD_REQUEST, e.to_string())
}

/// `GET /api/profiles`.
pub async fn list(State(st): State<Shared>, _: Authed) -> Result<Json<Vec<Profile>>, Error> {
    Ok(Json(st.db.profiles()?))
}

/// `POST /api/profiles` (system admins).
pub async fn create(
    State(st): State<Shared>,
    Admin(s): Admin,
    Json(req): Json<SetProfile>,
) -> Result<Json<Profile>, Error> {
    let p = st.db.create_profile(&req).map_err(bad)?;
    st.db.audit(Some(s.user.id), "profile-created", &format!("{} ({})", p.name, p.perms.to_text()));
    Ok(Json(p))
}

/// `PUT /api/profiles/{id}` (system admins).
pub async fn update(
    State(st): State<Shared>,
    Admin(s): Admin,
    Path(id): Path<i64>,
    Json(req): Json<SetProfile>,
) -> Result<Json<Profile>, Error> {
    let machines = st.db.machines_with_profile(id)?;
    let before = st.db.snapshot(Some(&machines))?;
    let p = st.db.update_profile(id, &req).map_err(bad)?;
    let mut touched = st.db.revoke_lost(before)?;
    // Agents given this profile on a computer start again with what it allows now.
    for m in st.db.machines_with_agent_profile(id)? {
        st.db.revoke_agents_on(m)?;
        touched.push(m);
    }
    st.wake(&touched);
    st.db.audit(Some(s.user.id), "profile-changed", &format!("{} ({})", p.name, p.perms.to_text()));
    Ok(Json(p))
}

/// `DELETE /api/profiles/{id}` (system admins): only one no share uses.
pub async fn delete(State(st): State<Shared>, Admin(s): Admin, Path(id): Path<i64>) -> Result<StatusCode, Error> {
    let name = st.db.profile(id)?.map(|p| p.name).unwrap_or_default();
    st.db.delete_profile(id).map_err(bad)?;
    st.db.audit(Some(s.user.id), "profile-deleted", &name);
    Ok(StatusCode::NO_CONTENT)
}

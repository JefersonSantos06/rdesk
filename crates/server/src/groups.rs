//! Groups API. Anyone can create a group (and becomes its admin). Each member has group
//! permissions ([`GroupPerms`]): add or remove people, change what other members may do,
//! add or remove computers, rename, delete. Admins have all of them; a group keeps at least
//! one admin. Nobody gives or takes away more than they have themselves. System admins may
//! do everything (to fix a stuck group), except sharing computers they do not manage.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use rdesk_proto::api::{
    AddMember, Group, GroupMachine, GroupMember, GroupRef, GroupRole, GroupShare, NewGroup, SetRole, ShareRole,
    UserRef, Visibility,
};
use rdesk_proto::{GroupPerm, GroupPerms};

use crate::access::{GroupRow, MachineRow};
use crate::api::{Authed, Error};
use crate::db::{Session, User, now};
use crate::state::Shared;

fn err(code: StatusCode, msg: impl Into<String>) -> Error {
    Error(code, msg.into())
}

/// What `user` may do in `g`: a member's permissions, everything for a system admin.
fn perms_in(g: &GroupRow, user: &User) -> GroupPerms {
    if user.is_admin { GroupPerms::ALL } else { g.perms_of(user.id) }
}

fn view(st: &Shared, g: &GroupRow, viewer: &User) -> Result<Group, Error> {
    let mine = g.members.iter().find(|(u, _)| *u == viewer.id).map(|(_, p)| *p);
    Ok(Group {
        id: g.id,
        name: g.name.clone(),
        machine_count: shared_with(st, g, viewer)?.len() as u32,
        my_role: mine.map(GroupRole::of),
        my_group_perms: Some(perms_in(g, viewer)),
        members: g
            .members
            .iter()
            .filter_map(|(u, p)| {
                st.db.user(*u).ok().flatten().map(|u| GroupMember {
                    user: UserRef { id: u.id, email: u.email, name: u.name },
                    role: GroupRole::of(*p),
                    group_perms: Some(*p),
                })
            })
            .collect(),
    })
}

/// A computer shared with a group: the share's profile and end.
struct GroupShareRow {
    machine: MachineRow,
    profile: i64,
    until: Option<i64>,
    active: bool,
}

/// The computers shared with `g` that `viewer` sees listed: every active one, and inactive
/// ones (a private computer) only for whoever manages that computer, may take computers out
/// of the group, or is a system admin.
fn shared_with(st: &Shared, g: &GroupRow, viewer: &User) -> Result<Vec<GroupShareRow>, Error> {
    let mut out = Vec::new();
    let removes = perms_in(g, viewer).has(GroupPerm::RemoveMachines);
    for id in st.db.machines_shared_with_group(g.id)? {
        let Some(m) = st.db.machine(id)? else { continue };
        let Some(line) = st.db.shares(id)?.into_iter().find(|l| l.group && l.id == g.id) else { continue };
        let active = m.visibility != Visibility::Private && line.until.is_none_or(|u| u > now());
        if active || removes || st.db.can_manage(viewer.id, &m)? {
            out.push(GroupShareRow { machine: m, profile: line.profile, until: line.until, active });
        }
    }
    out.sort_by_key(|s| s.machine.name.to_lowercase());
    Ok(out)
}

fn group(st: &Shared, id: i64) -> Result<GroupRow, Error> {
    st.db.group(id)?.ok_or_else(|| err(StatusCode::NOT_FOUND, "no such group"))
}

/// The group, if `s` may do `what` in it.
fn allowed(st: &Shared, id: i64, s: &Session, what: GroupPerm) -> Result<GroupRow, Error> {
    let g = group(st, id)?;
    if !perms_in(&g, &s.user).has(what) {
        let msg = match what {
            GroupPerm::AddMembers => "you cannot add people to this group",
            GroupPerm::RemoveMembers => "you cannot remove people from this group",
            GroupPerm::Roles => "you cannot change what members may do in this group",
            GroupPerm::AddMachines => "you cannot add computers to this group",
            GroupPerm::RemoveMachines => "you cannot take computers out of this group",
            GroupPerm::Rename => "you cannot rename this group",
            GroupPerm::Delete => "you cannot delete this group",
        };
        return Err(err(StatusCode::FORBIDDEN, msg));
    }
    Ok(g)
}

/// Nobody gives (or takes away) group permissions they do not have themselves.
fn within(g: &GroupRow, user: &User, p: GroupPerms) -> Result<(), Error> {
    if !perms_in(g, user).covers(p) {
        return Err(err(
            StatusCode::FORBIDDEN,
            "you cannot give or take away permissions you do not have in this group",
        ));
    }
    Ok(())
}

/// Membership and share changes change who may access the machines shared with the group.
fn with_revocations<T>(st: &Shared, group: i64, f: impl FnOnce() -> anyhow::Result<T>) -> Result<T, Error> {
    let machines = st.db.machines_shared_with_group(group)?;
    let before = st.db.snapshot(Some(&machines))?;
    let out = f().map_err(|e| err(StatusCode::BAD_REQUEST, e.to_string()))?;
    let touched = st.db.revoke_lost(before)?;
    st.wake(&touched);
    Ok(out)
}

/// `GET /api/groups`: the groups I am in (system admins: all of them).
pub async fn list(State(st): State<Shared>, Authed(s): Authed) -> Result<Json<Vec<Group>>, Error> {
    let gs = st.db.groups()?;
    Ok(Json(
        gs.iter()
            .filter(|g| s.user.is_admin || g.is_member(s.user.id))
            .map(|g| view(&st, g, &s.user))
            .collect::<Result<_, _>>()?,
    ))
}

/// `GET /api/groups/{id}/machines`: the computers shared with the group (its members and
/// system admins).
pub async fn machines(
    State(st): State<Shared>,
    Authed(s): Authed,
    Path(id): Path<i64>,
) -> Result<Json<Vec<GroupMachine>>, Error> {
    let g = group(&st, id)?;
    if !s.user.is_admin && !g.is_member(s.user.id) {
        return Err(err(StatusCode::FORBIDDEN, "only the group's members see its computers"));
    }
    let profiles: std::collections::HashMap<i64, rdesk_proto::Perms> =
        st.db.profiles()?.into_iter().map(|p| (p.id, p.perms)).collect();
    let list = shared_with(&st, &g, &s.user)?
        .into_iter()
        .map(|sh| {
            Ok(GroupMachine {
                machine: crate::machines::view(&st, &sh.machine, Some(s.user.id))?,
                role: profiles.get(&sh.profile).map_or(ShareRole::View, |p| ShareRole::closest(*p)),
                active: sh.active,
                profile: sh.profile,
                until: sh.until,
            })
        })
        .collect::<Result<_, Error>>()?;
    Ok(Json(list))
}

/// `PUT /api/groups/{id}/machines/{machine}`: share a computer one manages with the group (or
/// change how). Needs [`GroupPerm::AddMachines`]. A private computer becomes shared.
pub async fn set_machine(
    State(st): State<Shared>,
    Authed(s): Authed,
    Path((id, machine)): Path<(i64, i64)>,
    Json(req): Json<GroupShare>,
) -> Result<Json<GroupMachine>, Error> {
    let g = allowed(&st, id, &s, GroupPerm::AddMachines)?;
    let m = st.db.machine(machine)?.ok_or_else(|| err(StatusCode::NOT_FOUND, "no such computer"))?;
    if !st.db.can_manage(s.user.id, &m)? {
        return Err(err(StatusCode::FORBIDDEN, "only who registered this computer and its managers can share it"));
    }
    st.db.profile(req.profile)?.ok_or_else(|| err(StatusCode::BAD_REQUEST, "no such access profile"))?;
    if req.until.is_some_and(|u| u <= now()) {
        return Err(err(StatusCode::BAD_REQUEST, "a share cannot end in the past"));
    }
    let before = st.db.snapshot(Some(&[machine]))?;
    st.db
        .set_group_share(machine, id, req.profile, req.until)
        .map_err(|e| err(StatusCode::BAD_REQUEST, e.to_string()))?;
    if m.visibility == Visibility::Private {
        st.db.set_visibility(machine, Visibility::Shared)?;
    }
    let touched = st.db.revoke_lost(before)?;
    st.wake(&touched);
    st.db.audit(Some(s.user.id), "group-machine-added", &format!("{} → {}", m.name, g.name));
    let m = st.db.machine(machine)?.ok_or_else(|| err(StatusCode::NOT_FOUND, "no such computer"))?;
    let profile = st.db.profile(req.profile)?.map(|p| p.perms).unwrap_or_default();
    Ok(Json(GroupMachine {
        machine: crate::machines::view(&st, &m, Some(s.user.id))?,
        role: ShareRole::closest(profile),
        active: m.visibility != Visibility::Private,
        profile: req.profile,
        until: req.until,
    }))
}

/// `DELETE /api/groups/{id}/machines/{machine}`: take a computer out of the group. Needs
/// [`GroupPerm::RemoveMachines`], or managing that computer.
pub async fn remove_machine(
    State(st): State<Shared>,
    Authed(s): Authed,
    Path((id, machine)): Path<(i64, i64)>,
) -> Result<StatusCode, Error> {
    let g = group(&st, id)?;
    let m = st.db.machine(machine)?.ok_or_else(|| err(StatusCode::NOT_FOUND, "no such computer"))?;
    if !perms_in(&g, &s.user).has(GroupPerm::RemoveMachines) && !st.db.can_manage(s.user.id, &m)? {
        return Err(err(StatusCode::FORBIDDEN, "you cannot take computers out of this group"));
    }
    let before = st.db.snapshot(Some(&[machine]))?;
    if !st.db.remove_group_share(machine, id)? {
        return Err(err(StatusCode::NOT_FOUND, "this computer is not in the group"));
    }
    let touched = st.db.revoke_lost(before)?;
    st.wake(&touched);
    st.db.audit(Some(s.user.id), "group-machine-removed", &format!("{} ✕ {}", m.name, g.name));
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /api/groups/all`: every group's name (to share a computer with).
pub async fn all(State(st): State<Shared>, _: Authed) -> Result<Json<Vec<GroupRef>>, Error> {
    Ok(Json(st.db.groups()?.into_iter().map(|g| GroupRef { id: g.id, name: g.name }).collect()))
}

pub async fn create(
    State(st): State<Shared>,
    Authed(s): Authed,
    Json(req): Json<NewGroup>,
) -> Result<Json<Group>, Error> {
    let id = st.db.create_group(&req.name, s.user.id)?;
    st.db.audit(Some(s.user.id), "group-created", req.name.trim());
    Ok(Json(view(&st, &group(&st, id)?, &s.user)?))
}

pub async fn rename(
    State(st): State<Shared>,
    Authed(s): Authed,
    Path(id): Path<i64>,
    Json(req): Json<NewGroup>,
) -> Result<Json<Group>, Error> {
    allowed(&st, id, &s, GroupPerm::Rename)?;
    st.db.rename_group(id, &req.name)?;
    Ok(Json(view(&st, &group(&st, id)?, &s.user)?))
}

pub async fn delete(State(st): State<Shared>, Authed(s): Authed, Path(id): Path<i64>) -> Result<StatusCode, Error> {
    let g = allowed(&st, id, &s, GroupPerm::Delete)?;
    with_revocations(&st, id, || st.db.delete_group(id))?;
    st.db.audit(Some(s.user.id), "group-deleted", &g.name);
    Ok(StatusCode::NO_CONTENT)
}

/// Add a person. Needs [`GroupPerm::AddMembers`]; giving them group permissions also needs
/// [`GroupPerm::Roles`] and having those permissions oneself.
pub async fn add_member(
    State(st): State<Shared>,
    Authed(s): Authed,
    Path(id): Path<i64>,
    Json(req): Json<AddMember>,
) -> Result<Json<Group>, Error> {
    let g = allowed(&st, id, &s, GroupPerm::AddMembers)?;
    let perms = req.perms();
    if perms != GroupPerms::NONE {
        allowed(&st, id, &s, GroupPerm::Roles)?;
        within(&g, &s.user, perms)?;
    }
    let u = st
        .db
        .user_by_email(&req.email)?
        .ok_or_else(|| err(StatusCode::BAD_REQUEST, format!("{} is not a user of this server", req.email.trim())))?;
    if g.is_member(u.id) {
        return Err(err(StatusCode::CONFLICT, format!("{} is in the group already", u.email)));
    }
    with_revocations(&st, id, || st.db.set_member(id, u.id, perms))?;
    st.db.audit(Some(s.user.id), "group-member-added", &format!("{} → {} ({})", u.email, g.name, perms.to_text()));
    Ok(Json(view(&st, &group(&st, id)?, &s.user)?))
}

/// Change what a member may do in the group. Needs [`GroupPerm::Roles`], and having both what
/// they had and what they get.
pub async fn set_role(
    State(st): State<Shared>,
    Authed(s): Authed,
    Path((id, user)): Path<(i64, i64)>,
    Json(req): Json<SetRole>,
) -> Result<Json<Group>, Error> {
    let g = allowed(&st, id, &s, GroupPerm::Roles)?;
    if !g.is_member(user) {
        return Err(err(StatusCode::NOT_FOUND, "not a member"));
    }
    let perms = req.perms();
    within(&g, &s.user, g.perms_of(user).union(perms))?;
    st.db.set_member(id, user, perms).map_err(|e| err(StatusCode::BAD_REQUEST, e.to_string()))?;
    st.db.audit(Some(s.user.id), "group-member-role", &format!("{} in {} ({})", user, g.name, perms.to_text()));
    Ok(Json(view(&st, &group(&st, id)?, &s.user)?))
}

/// Remove a member; anyone may remove themselves (leave). Removing someone else needs
/// [`GroupPerm::RemoveMembers`] and having every group permission they have.
pub async fn remove_member(
    State(st): State<Shared>,
    Authed(s): Authed,
    Path((id, user)): Path<(i64, i64)>,
) -> Result<StatusCode, Error> {
    let g = if user != s.user.id {
        let g = allowed(&st, id, &s, GroupPerm::RemoveMembers)?;
        within(&g, &s.user, g.perms_of(user))?;
        g
    } else {
        group(&st, id)?
    };
    with_revocations(&st, id, || st.db.remove_member(id, user))?;
    st.db.audit(Some(s.user.id), "group-member-removed", &format!("{} ✕ {}", user, g.name));
    Ok(StatusCode::NO_CONTENT)
}

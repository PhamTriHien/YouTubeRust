use crate::state::{AppContext, AuthState, NavState};
use dioxus::prelude::*;
use yt_core::AuthSession;
use yt_store::{AccountsVault, SavedAccount};

pub fn saved_account_display(acc: &SavedAccount) -> (String, Option<String>, Option<String>, char) {
    let info = acc.session.account.as_ref();
    let name = info
        .map(|a| a.name.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            acc.session
                .channels
                .iter()
                .find(|c| c.selected)
                .map(|c| c.name.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "YouTube account".to_string());
    let subtitle = info
        .and_then(|a| a.email.as_deref().or(a.handle.as_deref()))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let avatar = info
        .and_then(|a| a.avatar.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let initial = name
        .chars()
        .next()
        .unwrap_or('U')
        .to_uppercase()
        .next()
        .unwrap_or('U');
    (name, subtitle, avatar, initial)
}

fn flush_outgoing_active_to_vault(ctx: &AppContext) {
    if ctx.yt.is_signed_in() {
        let cur = ctx.yt.auth_session();
        let studio = ctx.yt.studio_oauth();
        let _ = ctx.store.account_sync_active(Some(&cur), studio.as_ref());
    }
}

fn apply_active_swap(
    ctx: &AppContext,
    mut auth: AuthState,
    mut nav: NavState,
    target: Option<&SavedAccount>,
    vault: AccountsVault,
) {
    ctx.uploads
        .on_account_changed(target.map(|a| a.id.as_str()));
    ctx.yt.swap_account_session(
        target.map(|a| a.session.clone()),
        target.and_then(|a| a.studio_oauth.clone()),
    );
    ctx.store.clear_caches();
    ctx.proxy.clear_remote_entries();
    auth.unseen_notifs.set(0);
    auth.sync_status.set(None);
    auth.active_uploads.set(ctx.uploads.active_count());
    auth.apply_vault(vault, &ctx.yt);
    nav.bump_subs();
    nav.bump_playlists();
}

fn spawn_post_switch_sync(
    ctx: &AppContext,
    mut auth: AuthState,
    mut nav: NavState,
    push_local_unlinked: bool,
    verify_web: bool,
) {
    let yt = ctx.yt.clone();
    let store = ctx.store.clone();
    let expected_gen = yt.auth_generation();
    spawn(async move {
        if verify_web && yt.has_web_auth() {
            let _ = yt.verify_web_session().await;
            if yt.auth_generation() != expected_gen {
                return;
            }
            if yt.take_auth_dirty() {
                auth.refresh_from_client(&yt, &store);
            }
        }
        if yt.auth_generation() != expected_gen {
            return;
        }
        if yt.has_web_auth()
            && let Ok(cnt) = yt.unseen_notification_count().await
            && yt.auth_generation() == expected_gen
        {
            auth.unseen_notifs.set(cnt);
        }
        if yt.is_signed_in()
            && crate::playlist_sync::sync_playlists_with_cloud(&yt, &store, push_local_unlinked)
                .await
                .is_ok()
            && yt.auth_generation() == expected_gen
        {
            nav.bump_playlists();
        }
    });
}

pub async fn switch_to_account(
    ctx: &AppContext,
    auth: AuthState,
    nav: NavState,
    account_id: &str,
) -> Result<(), String> {
    flush_outgoing_active_to_vault(ctx);
    let (target, vault) = ctx
        .store
        .account_switch(account_id)
        .ok_or_else(|| "Account not found".to_string())?;
    apply_active_swap(ctx, auth, nav, Some(&target), vault);
    spawn_post_switch_sync(ctx, auth, nav, false, true);
    Ok(())
}

pub async fn activate_new_account(
    ctx: &AppContext,
    auth: AuthState,
    nav: NavState,
    new_session: AuthSession,
) {
    flush_outgoing_active_to_vault(ctx);
    let (new_id, vault) = ctx.store.account_upsert_and_activate(new_session, None, false);
    let is_first_account = vault.accounts.len() == 1;
    let target = vault.accounts.iter().find(|a| a.id == new_id).cloned();
    apply_active_swap(ctx, auth, nav, target.as_ref(), vault);
    let has_web = ctx.yt.has_web_auth();
    if has_web || ctx.yt.is_signed_in() {
        spawn_post_switch_sync(ctx, auth, nav, is_first_account && has_web, false);
    }
}

pub async fn sign_out_account(
    ctx: &AppContext,
    auth: AuthState,
    nav: NavState,
    account_id: &str,
) {
    let before = ctx.store.accounts_vault_load();
    let was_active = before.active_id.as_deref() == Some(account_id);
    if !was_active {
        flush_outgoing_active_to_vault(ctx);
    }
    let (removed, next_active, vault) = ctx.store.account_remove(account_id);
    if let Some(rem) = removed {
        ctx.yt
            .revoke_session_tokens(&rem.session, rem.studio_oauth.as_ref())
            .await;
    }
    if was_active {
        apply_active_swap(ctx, auth, nav, next_active.as_ref(), vault);
        if next_active.is_some() {
            spawn_post_switch_sync(ctx, auth, nav, false, true);
        }
    } else {
        let mut auth_mut = auth;
        auth_mut.apply_vault(vault, &ctx.yt);
    }
}

pub async fn sign_out_all_accounts(ctx: &AppContext, auth: AuthState, nav: NavState) {
    let (removed_all, vault) = ctx.store.account_clear_all();
    for rem in &removed_all {
        ctx.yt
            .revoke_session_tokens(&rem.session, rem.studio_oauth.as_ref())
            .await;
    }
    apply_active_swap(ctx, auth, nav, None, vault);
}

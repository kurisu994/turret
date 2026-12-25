//! 身份更新写后最终回读核验：逐字段比对 Set/Clear/Inherit 预期并同步修正写后事实。

use super::clone_registry::lock_std_mutex;
use super::identity_guard_support::IdentityFieldWriteFact;
use super::identity_write::verify_field_result_matches_readback;
use crate::ipc::{
    GpgSignFieldPatch, GpgSignSetting, RepoIdentityFieldWriteResult, RepoIdentitySnapshot,
    StringFieldPatch,
};
use crate::repo_manager::WriteContext;
use std::sync::Mutex as StdMutex;

/// 最终回读核验所使用的三个身份字段补丁引用。
pub(super) struct IdentityReadbackPatches<'a> {
    pub(super) user_name: &'a StringFieldPatch,
    pub(super) user_email: &'a StringFieldPatch,
    pub(super) gpg_sign: &'a GpgSignFieldPatch,
}

/// 按 Set/Clear/Inherit 预期语义逐字段核对最终回读本地值，并同步更新逐字段写后事实。
pub(super) fn verify_identity_readback_results(
    patches: IdentityReadbackPatches<'_>,
    snapshot: &RepoIdentitySnapshot,
    results: &mut [RepoIdentityFieldWriteResult],
    field_facts: &mut [IdentityFieldWriteFact; 3],
    field_facts_shared: &StdMutex<[IdentityFieldWriteFact; 3]>,
    ctx: &WriteContext,
) {
    let IdentityReadbackPatches {
        user_name: user_name_patch,
        user_email: user_email_patch,
        gpg_sign: gpg_sign_patch,
    } = patches;
    // 按 Set / Clear / Inherit 预期语义逐字段核对最终回读本地值，确保成功判定与真实配置严格一致
    match user_name_patch {
        StringFieldPatch::Keep => {}
        StringFieldPatch::Set { value } => {
            let actual = snapshot
                .user_name
                .local_value
                .as_deref()
                .unwrap_or("<unset>");
            let before_ok = results[0].succeeded;
            verify_field_result_matches_readback(
                &mut results[0],
                value,
                actual,
                snapshot.user_name.local_value.as_deref() == Some(value.as_str()),
                &ctx.operation_id,
                ctx,
            );
            if before_ok
                && !results[0].succeeded
                && field_facts[0] == IdentityFieldWriteFact::VerifiedMutated
            {
                field_facts[0] = IdentityFieldWriteFact::MutatedThenReadbackMismatch;
                *lock_std_mutex(field_facts_shared) = *field_facts;
            }
        }
        StringFieldPatch::Clear => {
            let actual = snapshot
                .user_name
                .local_value
                .as_deref()
                .unwrap_or("<unset>");
            let before_ok = results[0].succeeded;
            verify_field_result_matches_readback(
                &mut results[0],
                "<unset>",
                actual,
                snapshot.user_name.local_value.is_none(),
                &ctx.operation_id,
                ctx,
            );
            if before_ok
                && !results[0].succeeded
                && field_facts[0] == IdentityFieldWriteFact::VerifiedMutated
            {
                field_facts[0] = IdentityFieldWriteFact::MutatedThenReadbackMismatch;
                *lock_std_mutex(field_facts_shared) = *field_facts;
            }
        }
    }

    match user_email_patch {
        StringFieldPatch::Keep => {}
        StringFieldPatch::Set { value } => {
            let actual = snapshot
                .user_email
                .local_value
                .as_deref()
                .unwrap_or("<unset>");
            let before_ok = results[1].succeeded;
            verify_field_result_matches_readback(
                &mut results[1],
                value,
                actual,
                snapshot.user_email.local_value.as_deref() == Some(value.as_str()),
                &ctx.operation_id,
                ctx,
            );
            if before_ok
                && !results[1].succeeded
                && field_facts[1] == IdentityFieldWriteFact::VerifiedMutated
            {
                field_facts[1] = IdentityFieldWriteFact::MutatedThenReadbackMismatch;
                *lock_std_mutex(field_facts_shared) = *field_facts;
            }
        }
        StringFieldPatch::Clear => {
            let actual = snapshot
                .user_email
                .local_value
                .as_deref()
                .unwrap_or("<unset>");
            let before_ok = results[1].succeeded;
            verify_field_result_matches_readback(
                &mut results[1],
                "<unset>",
                actual,
                snapshot.user_email.local_value.is_none(),
                &ctx.operation_id,
                ctx,
            );
            if before_ok
                && !results[1].succeeded
                && field_facts[1] == IdentityFieldWriteFact::VerifiedMutated
            {
                field_facts[1] = IdentityFieldWriteFact::MutatedThenReadbackMismatch;
                *lock_std_mutex(field_facts_shared) = *field_facts;
            }
        }
    }

    match gpg_sign_patch {
        GpgSignFieldPatch::Keep => {}
        GpgSignFieldPatch::Set { value } => {
            let expected_label = format!("{value:?}");
            let actual_label = format!("{:?}", snapshot.gpg_sign.local_setting);
            let before_ok = results[2].succeeded;
            verify_field_result_matches_readback(
                &mut results[2],
                &expected_label,
                &actual_label,
                snapshot.gpg_sign.local_setting == *value,
                &ctx.operation_id,
                ctx,
            );
            if before_ok
                && !results[2].succeeded
                && field_facts[2] == IdentityFieldWriteFact::VerifiedMutated
            {
                field_facts[2] = IdentityFieldWriteFact::MutatedThenReadbackMismatch;
                *lock_std_mutex(field_facts_shared) = *field_facts;
            }
        }
        GpgSignFieldPatch::Clear => {
            let actual_label = format!("{:?}", snapshot.gpg_sign.local_setting);
            let before_ok = results[2].succeeded;
            verify_field_result_matches_readback(
                &mut results[2],
                "Inherit",
                &actual_label,
                snapshot.gpg_sign.local_setting == GpgSignSetting::Inherit,
                &ctx.operation_id,
                ctx,
            );
            if before_ok
                && !results[2].succeeded
                && field_facts[2] == IdentityFieldWriteFact::VerifiedMutated
            {
                field_facts[2] = IdentityFieldWriteFact::MutatedThenReadbackMismatch;
                *lock_std_mutex(field_facts_shared) = *field_facts;
            }
        }
    }
}

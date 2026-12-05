use super::document::DocumentVersion;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DocumentState {
    Opening,
    ReadyClean,
    ReadyDirty,
    Saving,
    Suspended,
    Error,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ExternalPollInput {
    pub(crate) expected: DocumentVersion,
    pub(crate) current: Option<DocumentVersion>,
    pub(crate) previous_candidate: Option<(DocumentVersion, u8)>,
    pub(crate) failed_version: Option<DocumentVersion>,
    pub(crate) reload_in_flight: bool,
    pub(crate) suspended: bool,
    pub(crate) has_unsaved_changes: bool,
    pub(crate) editor_dirty: bool,
    pub(crate) conflict_pending: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ExternalPollAction {
    Synchronized,
    ScanRename,
    Wait((DocumentVersion, u8)),
    Conflict((DocumentVersion, u8)),
    Resume((DocumentVersion, u8)),
    Reload((DocumentVersion, u8)),
}

/// `dirty` な Highlight イベントが、すでにキューされた Save の完了に先行することがある。
pub(crate) fn state_after_document_info(current: DocumentState, dirty: bool) -> DocumentState {
    if dirty && current == DocumentState::Saving {
        DocumentState::Saving
    } else if dirty {
        DocumentState::ReadyDirty
    } else {
        DocumentState::ReadyClean
    }
}

pub(crate) fn same_file_identity(left: DocumentVersion, right: DocumentVersion) -> bool {
    left.identity_primary == right.identity_primary
        && left.identity_secondary == right.identity_secondary
}

pub(crate) fn stable_external_version(
    candidate: Option<(DocumentVersion, u8)>,
) -> Option<DocumentVersion> {
    let (version, count) = candidate?;
    (count >= 2).then_some(version)
}

pub(crate) fn external_reload_is_ready(
    candidate: Option<(DocumentVersion, u8)>,
    failed: Option<DocumentVersion>,
    reload_in_flight: bool,
) -> bool {
    !reload_in_flight
        && stable_external_version(candidate).is_some_and(|version| failed != Some(version))
}

pub(crate) fn next_external_candidate(
    previous: Option<(DocumentVersion, u8)>,
    current: DocumentVersion,
) -> (DocumentVersion, u8) {
    let count = match previous {
        Some((candidate, count)) if candidate == current => count.saturating_add(1),
        _ => 1,
    };
    (current, count)
}

pub(crate) fn external_poll_action(input: ExternalPollInput) -> ExternalPollAction {
    if input.current == Some(input.expected) {
        return ExternalPollAction::Synchronized;
    }

    let Some(current) = input.current else {
        return ExternalPollAction::ScanRename;
    };
    if !same_file_identity(current, input.expected) {
        return ExternalPollAction::ScanRename;
    }

    external_change_action(input)
}

pub(crate) fn external_replacement_action(input: ExternalPollInput) -> Option<ExternalPollAction> {
    let current = input.current?;
    if current == input.expected || same_file_identity(current, input.expected) {
        return None;
    }
    Some(external_change_action(input))
}

fn external_change_action(input: ExternalPollInput) -> ExternalPollAction {
    let current = input
        .current
        .expect("external change actions require an observed file version");
    let candidate = next_external_candidate(input.previous_candidate, current);
    if !external_reload_is_ready(
        Some(candidate),
        input.failed_version,
        input.reload_in_flight,
    ) {
        return ExternalPollAction::Wait(candidate);
    }
    if input.suspended {
        return ExternalPollAction::Resume(candidate);
    }
    if input.has_unsaved_changes || input.editor_dirty || input.conflict_pending {
        return ExternalPollAction::Conflict(candidate);
    }
    ExternalPollAction::Reload(candidate)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_external_version_is_not_retried_until_a_new_stable_version_arrives() {
        let failed = DocumentVersion {
            identity_primary: 1,
            identity_secondary: 2,
            length: 3,
            modified: std::time::SystemTime::UNIX_EPOCH,
        };
        let next = DocumentVersion {
            length: 4,
            ..failed
        };
        assert!(!external_reload_is_ready(
            Some((failed, 2)),
            Some(failed),
            false
        ));
        assert!(!external_reload_is_ready(
            Some((next, 1)),
            Some(failed),
            false
        ));
        assert!(!external_reload_is_ready(
            Some((next, 2)),
            Some(failed),
            true
        ));
        assert!(external_reload_is_ready(
            Some((next, 2)),
            Some(failed),
            false
        ));
    }

    #[test]
    fn consecutive_versions_reset_stability_to_the_latest_candidate() {
        let first = DocumentVersion {
            identity_primary: 1,
            identity_secondary: 2,
            length: 10,
            modified: std::time::SystemTime::UNIX_EPOCH,
        };
        let second = DocumentVersion {
            length: 11,
            ..first
        };

        assert_eq!(next_external_candidate(None, first), (first, 1));
        assert_eq!(next_external_candidate(Some((first, 1)), first), (first, 2));
        assert_eq!(
            next_external_candidate(Some((first, 2)), second),
            (second, 1)
        );
        assert!(external_reload_is_ready(Some((second, 2)), None, false));
    }

    #[test]
    fn external_poll_reducer_separates_reload_conflict_and_rename_actions() {
        let expected = DocumentVersion {
            identity_primary: 7,
            identity_secondary: 8,
            length: 10,
            modified: std::time::SystemTime::UNIX_EPOCH,
        };
        let direct_overwrite = DocumentVersion {
            length: 11,
            ..expected
        };
        let input = |current,
                     previous_candidate,
                     has_unsaved_changes,
                     editor_dirty,
                     conflict_pending,
                     reload_in_flight| ExternalPollInput {
            expected,
            current,
            previous_candidate,
            failed_version: None,
            reload_in_flight,
            suspended: false,
            has_unsaved_changes,
            editor_dirty,
            conflict_pending,
        };

        assert_eq!(
            external_poll_action(input(
                Some(direct_overwrite),
                None,
                false,
                false,
                false,
                false,
            )),
            ExternalPollAction::Wait((direct_overwrite, 1))
        );
        assert_eq!(
            external_poll_action(input(
                Some(direct_overwrite),
                Some((direct_overwrite, 1)),
                false,
                false,
                false,
                false,
            )),
            ExternalPollAction::Reload((direct_overwrite, 2))
        );
        assert_eq!(
            external_poll_action(input(
                Some(direct_overwrite),
                Some((direct_overwrite, 1)),
                false,
                true,
                false,
                false,
            )),
            ExternalPollAction::Conflict((direct_overwrite, 2))
        );
        assert_eq!(
            external_poll_action(input(
                Some(direct_overwrite),
                Some((direct_overwrite, 1)),
                false,
                false,
                true,
                false,
            )),
            ExternalPollAction::Conflict((direct_overwrite, 2))
        );
        assert_eq!(
            external_poll_action(input(
                Some(direct_overwrite),
                Some((direct_overwrite, 1)),
                false,
                false,
                false,
                true,
            )),
            ExternalPollAction::Wait((direct_overwrite, 2))
        );

        let replacement = DocumentVersion {
            identity_primary: 9,
            ..direct_overwrite
        };
        assert_eq!(
            external_poll_action(input(Some(replacement), None, false, false, false, false,)),
            ExternalPollAction::ScanRename
        );
        assert_eq!(
            external_poll_action(input(None, None, false, false, false, false,)),
            ExternalPollAction::ScanRename
        );
    }

    #[test]
    fn suspended_external_version_requires_stable_valid_resume_before_adoption() {
        let expected = DocumentVersion {
            identity_primary: 11,
            identity_secondary: 12,
            length: 20,
            modified: std::time::SystemTime::UNIX_EPOCH,
        };
        let current = DocumentVersion {
            length: 21,
            ..expected
        };
        let input = |previous_candidate, failed_version| ExternalPollInput {
            expected,
            current: Some(current),
            previous_candidate,
            failed_version,
            reload_in_flight: false,
            suspended: true,
            has_unsaved_changes: false,
            editor_dirty: false,
            conflict_pending: false,
        };

        assert_eq!(
            external_poll_action(input(None, None)),
            ExternalPollAction::Wait((current, 1))
        );
        assert_eq!(
            external_poll_action(input(Some((current, 1)), None)),
            ExternalPollAction::Resume((current, 2))
        );
        assert_eq!(
            external_poll_action(input(Some((current, 1)), Some(current))),
            ExternalPollAction::Wait((current, 2))
        );
    }
}

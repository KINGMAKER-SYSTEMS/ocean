# Extension Stage A: which test shows what

**Status:** evidence, not an acceptance. Accepting A3a, A3b, A5 or Stage A stays a
decision of the operator, after an independent review.
**Contract:** sections 19 and 20 of the
[Stage A manifest](2026-07-27-ocean-extension-stage-a-implementation-manifest.md), with the
[rulings of 2026-12-15](2026-10-03-ocean-extension-a3b-contract-amendment.md).
**Covers:** packages from a local folder. Installs from Git are not in this branch,
and neither are their tests.

Every test named here runs in the required check on Linux, and on macOS too when a
change can matter there. None is ignored and none has to be started by hand. All of them use invented packages in
temporary folders and a scripted or fake model. To run them:

```bash
cargo test --locked -p ocean-daemon --bin ocean-daemon -- acceptance extension_ permission_
cargo test --locked -p ocean-daemon --test extension_startup
cargo test --locked -p ocean-agent-sdk -p ocean-extension
cargo test --locked -p ocean-cli --test extension_change --test extension_state
```

In the tables, `mutation`, `reader`, `writer` and `service` are the test modules of
`extension_registry/mutation`, `extension_registry`, `extension_registry/transaction` and
`extension_service` in `ocean-daemon`, `lifecycle` is the one of `extension_lifecycle`,
and `startup` is `tests/extension_startup.rs`.

## The life of one package (section 20)

`startup::the_example_counts_turns_from_its_install_to_its_removal` takes the
[turn counter](../examples/extensions/turn-counter/README.md) through all of it, with the
real daemon, the commands of `ocean` and the key that the daemon made. The rest
looks at one step closely.

| Step | Test |
| --- | --- |
| 1–3, 11, 12 install, look, trust, update, remove, install again, purge | `mutation::http_lifecycle_reconciles_supervisor_and_disable_reaps_before_200`, `mutation::failed_update_keeps_the_installed_version_trust_and_data`, `writer::a3a_retention_matrix_update_rollback_remove_reinstall_and_purge` |
| 4 identity, folders, environment, one process group | `service::strict_hello_ready_transport_and_minimal_environment_succeed`, `service::a_service_starts_in_its_package_folder_and_its_own_process_group`, `service::assigned_root_descriptors_survive_leaf_and_state_replacement_through_spawn` |
| 5 new and resumed sessions, permission, tools; an app sees no difference | `mutation::acceptance::a_service_hears_of_the_turns_that_run_while_it_is_on`, `mutation::acceptance::a_service_hears_that_a_tool_ran_but_not_what_it_did` |
| 6 lag, replay and reset | `mutation::acceptance::a_service_that_stops_reading_holds_up_no_turn`, `service::acceptance::what_does_not_fit_the_queue_is_told_as_one_lag`, `service::acceptance::every_reason_for_a_reset_has_its_own_rule` |
| 7 off and on again, a wider scope | `mutation::acceptance::a_service_hears_of_the_turns_that_run_while_it_is_on`, `mutation::acceptance::a_project_that_joins_brings_none_of_its_past` |
| 8 crashes, waits, circuit | `mutation::acceptance::a_service_that_crashed_goes_on_from_its_place_until_ocean_gives_up_on_it`, `service::acceptance::old_failures_and_a_long_healthy_time_are_forgiven` |
| 9 the next start of the daemon | `mutation::acceptance::a_service_hears_of_the_turns_that_run_while_it_is_on`, `startup::an_extension_can_be_removed_after_its_daemon_was_killed` |
| 10 off in one project, then everywhere | `mutation::a_disable_in_one_project_leaves_the_extension_on_in_the_other` |
| 13 one exact Git commit | open, see below |
| 14 turns after the removal | `mutation::acceptance::a_service_hears_of_the_turns_that_run_while_it_is_on` |

## The matrix (section 19)

Rows with several rules name the test of each part.

| Rule | Test |
| --- | --- |
| **19.1** frames, versions, unknown fields, sizes | `ocean-agent-sdk` `extension_lifecycle`, `service::transport_rejects_oversize_duplicate_unknown_and_resume_frames`, `lifecycle::the_largest_event_is_far_below_the_frame_limit`; the acceptance tests of `mutation` read every frame of the daemon back and compare its bytes |
| a late, second, newer or wider hello | `service::acceptance::a_wrong_introduction_ends_the_service` |
| nine kinds, `session_stopped` never | `lifecycle::nine_produced_kinds_map_and_reserved_session_stopped_never_emits` |
| sessions, new, resumed and refused | `lifecycle::ordinary_and_explicit_session_admission_helpers_preserve_truthful_order` |
| a permission is resolved once, for all five ways | `permission_policy_publishes_waiting_then_exactly_one_resolution_without_payloads`, `permission_waiter_cancel_race_is_deterministically_lifecycle_cancelled`, `permission_waiter_closure_is_separately_classified_as_cancelled` in `main.rs` |
| a refused tool never ran, a cancelled one is told as such, and no text of a turn is told | `mutation::acceptance::a_service_hears_that_a_tool_ran_but_not_what_it_did`, `lifecycle::metadata_only_wire_strips_every_forbidden_source_sentinel` |
| one end of each turn | `lifecycle::all_terminal_sources_and_cancellation_races_finalize_exactly_once`, `lifecycle::normal_orphan_and_panic_settlement_owners_share_one_authority` |
| order, and only the projects of the scope | `lifecycle::concurrent_session_order_is_global_sequence_and_per_scope_filterable`, `lifecycle::project_scope_is_captured_at_publication_and_delivery_does_not_widen` |
| nothing shared with the Observatory; a service gives no orders | `mutation::acceptance::extensions_and_the_observatory_share_nothing`, `service::acceptance::a_service_cannot_publish_or_give_an_order` |
| **19.2** limits of the history | `lifecycle::boot_ring_evicts_oldest_at_count_bound_and_keeps_sequence`, `lifecycle::boot_ring_evicts_oldest_at_byte_bound` |
| order of what waits for a service | `service::prioritized_control_lane_coalesces_without_an_unbounded_control_queue`, `service::acceptance::a_lag_goes_before_a_ping_and_nothing_after_a_shutdown` |
| exits, floods and silence | `service::post_ready_clean_eof_racing_leader_poll_is_always_unexpected_exit`, `service::malformed_post_ready_frame_is_a_protocol_violation`, `service::acceptance::each_frame_has_two_seconds_of_its_own`, `service::stderr_binary_newline_free_and_rate_flood_stay_bounded_and_redacted`, `service::startup_timeout_cleans_process_group_and_preserves_reason`, `service::three_missed_pongs_trigger_ping_timeout_and_full_cleanup`, `service::on_failure_crash_loop_opens_circuit_after_exact_threshold` |
| `daemon_stopping` only after a graceful end | `startup_tests::daemon_main_awaits_the_extension_host_before_serving`, `lifecycle::graceful_stop_is_exactly_once_and_rejects_every_later_producer` |
| **19.3** folder and program stay the checked ones | `service::acceptance::a_replaced_package_folder_is_not_where_the_service_runs`, `service::verified_executable_generation_survives_concurrent_path_replacement` |
| bindings | `writer::a3a_trust_requests_are_validated_before_any_preview`, `service::missing_reserved_and_unsupported_bindings_fail_before_spawn`, `service::acceptance::a_service_without_its_secret_is_never_started` |
| a secret is in no file, answer or log | `startup::a_secret_reaches_its_service_and_no_file_or_log_of_the_daemon`, `writer::acceptance::an_interrupted_change_leaves_no_secret_in_a_file`, `service::spawned_secret_target_is_exact_and_sentinel_never_reaches_status_surfaces` |
| no process is left, and no foreign one is hit | `service::abrupt_leader_exit_cleans_surviving_grandchild_before_reap`, `service::three_missed_pongs_trigger_ping_timeout_and_full_cleanup`, `service::reaped_real_leader_and_simulated_reused_pgid_issue_no_signal_syscall`; the acceptance tests of `mutation` for a disable, a crash, an open circuit and the end of the daemon |
| folders of the service | `service::assigned_roots_reject_symlink_replacement`, `service::temp_cleanup_is_descriptor_relative_and_refuses_a_replacement_generation` |
| Windows | `mutation::a_platform_without_a_writer_refuses_whoever_may_ask`, and the read-only Windows harness in `tests/windows-portability` |
| **19.4** the reader | the tests of `reader`, with `reader::acceptance` for grants out of order or without authority, files over their limit and hard links |
| revisions and the lock | `writer::acceptance::a_change_for_another_revision_writes_nothing`, `writer::a3a_expected_revision_and_exclusive_lock_serialize_writers`, `writer::a3a_readers_never_observe_a_mixed_generation_during_commits` |
| four copies at once hold up nobody | `writer::a3a_acquisition_runs_outside_the_state_lock_with_four_permits`, `mutation::a_held_install_leaves_reads_and_the_other_permits_free` |
| a crash at each of the eleven steps | `writer::a3a_crash_at_every_journal_step_rolls_back_before_commit_and_forward_after`, `writer::a3a_pending_cleanup_is_retired_when_the_id_is_installed_again` |
| install, trust and enable are three things | `writer::a3a_install_trust_enable_are_distinct_and_execute_no_package_code`, `writer::a3a_enable_rejects_untrusted_incompatible_declared_and_unbound_packages` |
| previews | `writer::a3a_grant_diff_is_stable_and_confirmation_binds_revision_and_notice`, `writer::acceptance::a_preview_does_not_depend_on_the_order_of_its_grants` |
| network and folder declarations | `writer::acceptance::a_package_that_wants_folders_is_refused_like_one_that_wants_the_network` |
| answers of a change | `mutation::committed_202_is_authoritative_and_a_retry_conflicts_instead_of_recommitting`, `mutation::an_unproven_fact_is_null_and_makes_the_answer_503`, `ocean-cli` `extension_change` |
| Git sources | open, see below |

## Runs

Made on 2026-12-25 for this document. No result of an earlier repository is counted.

- **Linux** (hosted, x86-64), after the merge of `main` on that day: all tests of
  `ocean-daemon`, `ocean-tui`, `ocean-cli` and `ocean-extension` passed, 1,903 of them
  in the daemon's own suite. After the corrections of a review, all tests of
  `ocean-daemon` and `ocean-cli` passed again.
- **macOS** (Apple Silicon): the 275 daemon tests about extensions and permissions and
  the tests of `extension_startup` passed, on a computer that was busy with other
  builds. All tests about extensions passed again after those corrections.
- **Broken on purpose.** Each of these changes to the code made the named test fail:

| Change | Test that failed |
| --- | --- |
| events from before an activation are sent | `a_project_that_joins_brings_none_of_its_past` |
| events of other projects are sent | `a_project_that_joins_brings_none_of_its_past` |
| a cancelled tool is told as an error | `a_service_hears_that_a_tool_ran_but_not_what_it_did` |
| publishing takes time | `a_service_that_stops_reading_holds_up_no_turn` |
| five healthy minutes forgive nothing; failures count for two minutes | `old_failures_and_a_long_healthy_time_are_forgiven` |
| a place before the activation is taken | `every_reason_for_a_reset_has_its_own_rule` |
| a service may ask for more than its manifest says | `a_wrong_introduction_ends_the_service` |
| a service starts in the folder of the daemon | `a_replaced_package_folder_is_not_where_the_service_runs` |
| the revision of a change is not compared | `a_change_for_another_revision_writes_nothing` |
| a wish for folders is not refused | `a_package_that_wants_folders_is_refused_like_one_that_wants_the_network` |
| hard links are not looked for | `a_payload_file_with_a_second_name_makes_the_package_invalid` |
| the environment of a service is logged | `a_secret_reaches_its_service_and_no_file_or_log_of_the_daemon` |
| `daemon_stopping` is never told | `daemon_main_awaits_the_extension_host_before_serving` |
| the example forgets its place | `the_example_counts_turns_from_its_install_to_its_removal` |
| a leftover temp folder counts as a running service | `an_extension_can_be_removed_after_its_daemon_was_killed` |
| a pending cleanup is recovered before the change that was cut off | `a3a_pending_cleanup_is_retired_when_the_id_is_installed_again` |

## Open

- **Git installs.** Step 13 of section 20 and the Git rule of section 19.4 have no
  test here, because the daemon refuses Git sources. They come with that slice.
- **A slow reader.** The two seconds of section 9.2 are the limit of one frame. A
  service that takes a frame just in time, each time, stays connected. The manifest
  does not say whether that is meant;
  `service::acceptance::each_frame_has_two_seconds_of_its_own` holds what happens now.
- **Off in one project.** A service that stays on for another project is restarted
  for its new scope. Section 20 does not say whether it should go on running;
  `mutation::a_disable_in_one_project_leaves_the_extension_on_in_the_other` holds what
  happens now.
- **The service of the tests** is a shell script, where section 20 asks for a small
  Rust program. What it receives is checked byte for byte by the test.
- **Windows** has no changes and no services, only the reader.
- **Review.** An independent review of the finished local slice is still to be done.

//! One set of tests for every machine (design/runtime.md, section 4.7).
//!
//! `local` and `posix` implement one interface, and nothing else keeps them
//! from drifting. A test here is a rule of operations.md about processes or
//! files: a function that takes the machine as its parameter, [`on::On`],
//! and knows nothing else about it. Its name starts with the number of the
//! section. The macro [`rules!`] makes a test of each rule for each machine,
//! so the name of a failed test names both: `ssh_sudo::s4_2_6_...`.
//!
//! | Machine | Runs |
//! |---|---|
//! | `local` | on every host |
//! | `dash`, `bash`, `busybox` | the scripts of `posix` through a local transport, with that program as `sh`, if the host has it |
//! | `sudo` | `sudo` over `local` to root, if `RCL_TEST_SUDO_PASSWORD` is set |
//! | `ssh`, `ssh_sudo` | the server of `RCL_TEST_SSH_PORT`, and `sudo` to root over it |
//! | `alpine`, `alpine_sudo` | the same for the server of `RCL_TEST_SSH_ALPINE_PORT`, whose shell and tools are BusyBox |
//! | `kept_dash` and so on | the rules about processes once more for each machine but `local`, whose processes outlive their connection now (sessions.md, section 5.4) |
//!
//! docs/testing.md says how to start the servers.

mod files;
mod labels;
mod machines;
mod on;
mod processes;
mod sources;

/// Makes the test `MACHINE::RULE` for each rule on each machine. A rule that
/// is not in the list is dead code, which fails the lint.
macro_rules! rules {
    (@on $machine:ident $($module:ident { $($rule:ident)* })*) => {
        mod $machine {
            $($(
                #[test]
                fn $rule() {
                    crate::machines::check(
                        stringify!($machine),
                        stringify!($rule),
                        crate::$module::$rule,
                    );
                }
            )*)*
        }
    };
    (processes { $($process:ident)* } $($other:tt)*) => {
        rules!(@machines processes { $($process)* } $($other)*);
        rules!(@on kept_dash processes { $($process)* });
        rules!(@on kept_bash processes { $($process)* });
        rules!(@on kept_busybox processes { $($process)* });
        rules!(@on kept_sudo processes { $($process)* });
        rules!(@on kept_ssh processes { $($process)* });
        rules!(@on kept_ssh_sudo processes { $($process)* });
        rules!(@on kept_alpine processes { $($process)* });
        rules!(@on kept_alpine_sudo processes { $($process)* });
    };
    (@machines $($module:ident { $($rule:ident)* })*) => {
        rules!(@on local $($module { $($rule)* })*);
        rules!(@on dash $($module { $($rule)* })*);
        rules!(@on bash $($module { $($rule)* })*);
        rules!(@on busybox $($module { $($rule)* })*);
        rules!(@on sudo $($module { $($rule)* })*);
        rules!(@on ssh $($module { $($rule)* })*);
        rules!(@on ssh_sudo $($module { $($rule)* })*);
        rules!(@on alpine $($module { $($rule)* })*);
        rules!(@on alpine_sudo $($module { $($rule)* })*);
    };
}

rules! {
    processes {
        s2_a_relative_path_starts_at_the_directory_of_the_session
        s3_1_the_elements_of_cmd_arrive_as_they_are
        s3_1_a_path_is_relative_to_the_working_directory
        s3_1_the_path_of_the_process_finds_the_program
        s3_1_a_program_that_cannot_start
        s3_2_the_entries_of_env_are_added
        s3_2_the_working_directory
        s3_2_the_input_arrives_and_ends
        s3_3_the_outputs_are_separate_and_complete
        s3_3_the_outputs_are_read_to_their_end
        s3_4_the_result_says_how_the_process_ended
        s3_5_a_deadline_ends_the_process_and_its_child
        s3_5_a_cancellation_ends_the_process_and_its_child
        s3_5_the_result_keeps_what_was_read
        s3_6_creates_and_removes_skip_the_process
        s3_7_sh_is_an_exec_of_the_shell
        s3_8_a_probe_accepts_every_exit_code
    }
    files {
        s4_a_path_that_the_system_does_not_allow
        s4_a_path_that_only_root_can_use
        s4_a_slash_at_the_end_is_part_of_the_path
        s4_an_owner_is_a_name_or_an_id
        s4_an_unknown_owner_changes_nothing
        s4_a_path_is_taken_as_it_is
        s4_1_fs_read_gives_the_text_of_a_regular_file
        s4_2_1_a_link_is_followed_and_stays
        s4_2_2_a_target_that_cannot_be_written
        s4_2_4_the_content_is_written_as_it_is
        s4_2_5_a_new_file_gets_its_group_and_mode
        s4_2_5_a_replaced_file_keeps_its_owner_and_mode
        s4_2_5_an_owner_that_cannot_be_kept
        s4_2_a_replaced_file_keeps_its_acl
        s4_2_a_replaced_file_keeps_its_attributes
        s4_2_a_new_file_gets_the_acl_of_its_directory
        s4_2_6_a_file_that_does_not_differ_stays
        s4_2_7_only_the_owner_and_the_mode_are_set_in_place
        s4_2_8_a_new_file_takes_the_place_of_the_target
        s4_2_without_content_the_file_must_exist
        s4_2_an_absent_file
        s4_2_validate_checks_the_new_file
        s4_2_validate_runs_a_program_of_the_machine
        s4_2_validate_that_is_ended_leaves_the_target
        s4_2_backup_keeps_the_content_before_the_change
        s4_2_backup_is_as_private_as_the_old_file
        s4_2_backup_that_cannot_be_written
        s4_3_fs_stat_describes_an_entry
        s4_4_fs_list_gives_the_entries_in_order
        s4_4_a_name_that_is_not_text
        s4_5_a_dry_run_changes_nothing
        s4_6_fs_bytes_reads_up_to_its_limit
        s4_7_a_new_directory_and_those_on_the_way
        s4_7_explicit_special_bits_of_a_directory
        s4_7_a_directory_that_exists
        s4_7_a_directory_that_another_writer_makes
        s4_7_a_failure_after_a_directory_on_the_way
        s4_7_an_absent_directory
        s4_8_link_makes_and_replaces_a_link
        s5_2_random_string_keeps_its_value_in_a_file
    }
    labels {
        s4_2_a_new_file_gets_the_label_of_the_policy
        s4_2_a_replaced_file_keeps_its_label
        s4_2_backup_gets_the_label_of_its_own_path
        s4_2_a_file_system_whose_files_have_one_label
        s4_2_a_label_that_is_refused_fails_the_step
        s4_2_a_label_of_the_policy_that_is_refused_is_a_warning
        s4_7_new_directories_get_the_label_of_the_policy
        s4_8_a_link_gets_the_label_of_the_policy
        s5_2_the_file_of_random_string_gets_the_label_of_the_policy
    }
    sources {
        n10_4_a_file_gets_its_content_from_a_source
        n10_4_a_source_that_fails_leaves_the_target
        n10_4_a_stop_of_a_source_says_whether_nothing_changed
        n10_4_a_comparison_writes_nothing
        n10_4_a_program_gets_its_input_from_a_source
        n10_4_a_program_never_sees_the_end_of_a_part
    }
}

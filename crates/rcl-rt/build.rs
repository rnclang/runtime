//! Fetches the pinned files of the specification into `rnclang/`, where the
//! contract files are, so that a new clone builds with `cargo build` alone
//! (design/architecture.md, section 2.3).

fn main() {
    rcl_spec::for_build();
}

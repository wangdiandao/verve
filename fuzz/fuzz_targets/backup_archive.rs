//! Backup restore after decryption: arbitrary ZIP bytes must never panic or exceed the size
//! limits, and every accepted `profiles/` / `overrides/` entry name must be a single normal path
//! segment that cannot leave its destination directory.

#![no_main]

use std::path::{Component, Path};

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(names) = verve_sync::fuzzing::parse_archive_payload(data) else {
        return;
    };
    let base = Path::new("profiles");
    for name in names.profiles.iter().chain(&names.overrides) {
        let mut components = Path::new(name).components();
        assert!(
            matches!(
                (components.next(), components.next()),
                (Some(Component::Normal(_)), None)
            ),
            "{name:?}"
        );
        assert!(!name.contains(['/', '\\']), "{name:?}");
        assert_eq!(base.join(name).parent(), Some(base), "{name:?}");
    }
});

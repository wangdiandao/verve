//! Runtime staging and kernel controller guards of `verve-service`: a name accepted for staging
//! must stay a direct child of the service-private directory, the staged config name must always
//! be safe, and accepted controller endpoints must stay inside the Verve kernel namespace.
//!
//! The guards are compiled from the service's own source file so the fuzzer exercises exactly
//! the code the privileged service runs.

#![no_main]

#[allow(dead_code)]
#[path = "../../crates/verve-service/src/path_guard.rs"]
mod path_guard;

use std::path::{Component, Path};

use libfuzzer_sys::fuzz_target;
use path_guard::{
    KERNEL_PIPE_PREFIX, KERNEL_SOCKET_NAME_PREFIX, KERNEL_SOCKET_NAME_SUFFIX, is_safe_staged_name,
    is_valid_kernel_pipe_name, is_valid_kernel_socket_path, sanitize_staged_config_filename,
    staged_child_path,
};

fn runtime_dir() -> &'static Path {
    if cfg!(windows) {
        Path::new(r"C:\ProgramData\Verve\service-runtime")
    } else {
        Path::new("/var/lib/verve/runtime")
    }
}

fn assert_direct_child(name: &str) {
    let base = runtime_dir();
    let Some(path) = staged_child_path(base, name) else {
        assert!(!is_safe_staged_name(name));
        return;
    };
    assert_eq!(path.parent(), Some(base), "{name:?} escaped to {path:?}");
    assert_eq!(
        path.file_name().and_then(|n| n.to_str()),
        Some(name),
        "{name:?}"
    );
    let rest: Vec<_> = path
        .strip_prefix(base)
        .expect("child of base")
        .components()
        .collect();
    assert!(
        matches!(rest.as_slice(), [Component::Normal(_)]),
        "{name:?}"
    );
    assert!(!name.contains(['/', '\\', ':', '\0']), "{name:?}");
    assert!(
        name != "." && name != ".." && !name.ends_with(['.', ' ']),
        "{name:?}"
    );
}

fuzz_target!(|input: (&str, &str)| {
    let (name, endpoint) = input;

    assert_direct_child(name);

    let staged = sanitize_staged_config_filename(Path::new(name));
    assert!(is_safe_staged_name(&staged), "{name:?} -> {staged:?}");
    assert_direct_child(&staged);
    let lower = staged.to_ascii_lowercase();
    assert!(
        lower.ends_with(".yaml") || lower.ends_with(".yml"),
        "{staged:?}"
    );
    assert!(
        !staged.starts_with('.') && !staged.contains(".."),
        "{staged:?}"
    );

    if is_valid_kernel_pipe_name(endpoint) {
        let slug = endpoint.strip_prefix(KERNEL_PIPE_PREFIX).expect("prefix");
        assert!(!slug.is_empty(), "{endpoint:?}");
        assert!(
            slug.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
            "{endpoint:?}"
        );
    }

    if is_valid_kernel_socket_path(endpoint) {
        let path = Path::new(endpoint);
        let mut components = path.components();
        assert_eq!(components.next(), Some(Component::RootDir), "{endpoint:?}");
        assert!(
            components.all(|c| matches!(c, Component::Normal(_))),
            "{endpoint:?}"
        );
        assert!(
            !endpoint.split('/').any(|s| s == ".." || s == "."),
            "{endpoint:?}"
        );
        let file = path
            .file_name()
            .and_then(|n| n.to_str())
            .expect("file name");
        assert!(file.starts_with(KERNEL_SOCKET_NAME_PREFIX), "{endpoint:?}");
        assert!(file.ends_with(KERNEL_SOCKET_NAME_SUFFIX), "{endpoint:?}");
    }
});

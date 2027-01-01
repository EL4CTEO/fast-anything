//! Files that never enter a private copy: installed packages, credentials and keys.

/// Literal names, or names with one wildcard at the start or the end.
pub const NAMES: &[&str] = &[
    "node_modules",
    ".venv",
    ".fast",
    ".env",
    ".env.*",
    ".npmrc",
    ".pypirc",
    ".netrc",
    "_netrc",
    ".htpasswd",
    ".dockercfg",
    ".aws",
    ".ssh",
    ".kube",
    ".gnupg",
    ".git-credentials",
    ".envrc",
    "id_rsa",
    "id_dsa",
    "id_ecdsa",
    "id_ecdsa_sk",
    "id_ed25519_sk",
    "id_ed25519",
    "*.pem",
    "*.key",
    "*.p12",
    "*.pfx",
    "*.ppk",
    "*.jks",
    "*.keystore",
    "*.kdbx",
    "*.tfstate",
    "*.tfstate.backup",
];

/// Whether one part of a path has such a name.
pub fn is_private(part: &str) -> bool {
    let part = part.to_lowercase();
    NAMES.iter().any(|name| {
        if let Some(end) = name.strip_prefix('*') {
            part.ends_with(end)
        } else if let Some(start) = name.strip_suffix('*') {
            part.starts_with(start)
        } else {
            part == *name
        }
    })
}

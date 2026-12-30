// Copyright 2026 The lspcheck Authors.
// SPDX-License-Identifier: Apache-2.0

//! Example profiles available offline, including in a standalone release binary.

macro_rules! profiles {
    ($($name:literal),+ $(,)?) => {
        &[$(($name, include_str!(concat!("../examples/profiles/", $name, ".toml")))),+]
    };
}

pub(super) const PROFILES: &[(&str, &str)] = profiles![
    "basedpyright",
    "bash-language-server",
    "clangd",
    "gopls",
    "jedi-language-server",
    "lemminx",
    "lua-language-server",
    "marksman",
    "pylsp",
    "ruff",
    "rust-analyzer",
    "taplo",
    "terraform-ls",
    "texlab",
    "typescript-language-server",
    "virgil-lsp",
    "vscode-json-language-server",
    "yaml-language-server",
    "zls",
];

#[cfg(test)]
mod tests {
    use super::PROFILES;
    use std::path::Path;

    #[test]
    fn every_example_is_bundled_once_in_name_order() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/profiles");
        let mut examples: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "toml"))
            .map(|path| path.file_stem().unwrap().to_str().unwrap().to_owned())
            .collect();
        examples.sort();
        assert_eq!(PROFILES.iter().map(|(name, _)| *name).collect::<Vec<_>>(), examples);
    }
}

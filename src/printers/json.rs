//! A printer that will report the results as JSON.

use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::{
    printers::{AnalyzedPaths, Printer},
    search_unused::{DepKind, PackageAnalysis},
};

/// JSON structure for a single crate's unused dependencies.
#[derive(Serialize)]
struct CrateUnusedDeps {
    /// The name of the package.
    package_name: String,
    /// Path to the Cargo.toml file.
    manifest_path: String,
    /// List of unused dependency names, from `[dependencies]` and `[dev-dependencies]`.
    unused: Vec<String>,
    /// List of unused dependency names, from `[build-dependencies]`.
    unused_build: Vec<String>,
    /// List of dependencies marked as ignored but actually used.
    ignored_used: Vec<String>,
}

/// JSON output structure for unused dependencies.
#[derive(Serialize)]
struct JsonOutput {
    /// List of crates with unused dependencies.
    crates: Vec<CrateUnusedDeps>,
}

/// Collects the results of every analyzed path and prints them as one JSON document.
#[derive(Default)]
pub struct JsonPrinter {
    crates: Vec<CrateUnusedDeps>,
}

impl Printer for JsonPrinter {
    fn print_version(&self, version: &str) -> anyhow::Result<()> {
        /// JSON output structure for the version.
        #[derive(Serialize)]
        struct VersionOutput<'a> {
            /// Version of the binary.
            version: &'a str,
        }

        let json_output = VersionOutput { version };

        println!("{}", serde_json::to_string(&json_output)?);
        Ok(())
    }

    fn print_paths<'a>(&self, _paths: AnalyzedPaths<'a>) {
        // Print nothing, Jon Snow.
    }

    fn print_results<'a>(
        &mut self,
        _path: &Path,
        results: &'a [(PackageAnalysis, &'a PathBuf)],
    ) -> anyhow::Result<()> {
        // Collect results for JSON output. The document is printed once, after all paths have
        // been analyzed (see `print_tail`), so stdout always holds a single JSON value.
        for (analysis, path) in results {
            let unused_of_kind = |kind: DepKind| {
                analysis
                    .unused
                    .iter()
                    .filter(|dep| dep.kind == kind)
                    .map(|dep| dep.name.clone())
                    .collect()
            };

            self.crates.push(CrateUnusedDeps {
                package_name: analysis.package_name.clone(),
                manifest_path: path.to_string_lossy().to_string(),
                unused: unused_of_kind(DepKind::Normal),
                unused_build: unused_of_kind(DepKind::Build),
                ignored_used: analysis.ignored_used.clone(),
            });
        }

        Ok(())
    }

    fn print_tail(&mut self, _has_unused_dependencies: bool) {
        if self.crates.is_empty() {
            // Render an empty JSON object when no path found unused dependencies.
            println!("{{}}");
            return;
        }

        let json_output = JsonOutput {
            crates: std::mem::take(&mut self.crates),
        };
        match serde_json::to_string(&json_output) {
            Ok(json) => println!("{json}"),
            Err(err) => eprintln!("Error: {err}"),
        }
    }
}

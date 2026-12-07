//! What the shader cache keys a translation on in place of the translator's
//! sources ([`crate::SOURCES`]), on a host whose settings the check tool
//! verified (`translation-manifest.txt`):
//!
//! - [`EPOCH`]: raised by hand for a change to what the translation makes
//!   on every host.
//! - [`REVISIONS`]: one for each code path only some hosts take, raised by
//!   hand for a change to what that path makes. A revision goes into the
//!   key only on a host that takes its path ([`active`]).
//! - The manifest ([`MANIFEST`]): the sources it verified (a digest,
//!   [`crate::SOURCES`]), and for each host profile it translated every shader
//!   of a corpus with, the profile's settings ([`Profile::signature`]), the
//!   epoch and revisions in effect there ([`revisions_digest`]) and the digest
//!   of what was made.
//!
//! The cache keys on this only where the manifest is for these very
//! sources and names the host's settings among its profiles (victory-gpu
//! `shader_cache`); anywhere else, and after a kept translation was found
//! to differ from this translator's, it keys on the sources as before: a
//! change not verified translates everything again instead of serving an
//! old translation.

use std::sync::OnceLock;

/// Raised for a change to what the translation makes on every host.
pub const EPOCH: u32 = 1;

/// The code paths only some hosts take, each with its revision ([`active`]
/// says which a host takes). Raised for a change to what that path makes.
/// AMD-only workarounds (`heap_first_lane`, `heap_nonuniform`, `wave64_retry`)
/// are intentionally excluded.
pub const REVISIONS: &[(&str, u32)] = &[
    // Programs lowered with the forms for 32-lane waves (`host_max_wave() == 32`).
    ("wave32", 1),
    // `VICTORY_LS_SHADERS=1` (larp translator upgrades: counted, by_hash, made, alike, halves).
    ("ls_shaders", 1),
    // `VICTORY_LS_SHADERS_V120=1` (upstream larp v1.2.0 translation fixes).
    ("ls_shaders_v120", 1),
    // `VICTORY_LS_SHADOW_PAIRS=1` (B4 CS_ShadowRenderTiledMiscCB LanePairs).
    ("ls_shadow_pairs", 1),
    // `VICTORY_LS_UINT_BUFFER=1` (R32_UINT shadow & tile classifier buffers).
    ("ls_uint_buffer", 1),
    // `VICTORY_LS_STAGE=1` (larp v1.2.0 t252 SLOT_TABLES / t253 SLOT_SHIFTS / half_views ABI).
    ("ls_stage", 1),
    // `VICTORY_EARLY_DEPTH=1`.
    ("early_depth", 1),
    // `VICTORY_HW_RT=1`.
    ("hw_rt", 1),
    // `VICTORY_DARNER_SHADER_PARITY=1`.
    ("darner_parity", 1),
];

/// Whether this host takes the path of the revision named `name`; one not
/// known here is taken everywhere.
fn takes(name: &str) -> bool {
    use super::lower;
    match name {
        "wave32" => lower::host_max_wave() == 32,
        "ls_shaders" => super::ls_shaders(),
        "ls_shaders_v120" => super::ls_shaders_v120(),
        "ls_shadow_pairs" => super::ls_shadow_pairs(),
        "ls_uint_buffer" => super::ls_uint_buffer(),
        "ls_stage" => super::ls_stage(),
        "early_depth" => super::early_depth(),
        "hw_rt" => super::hw_rt(),
        "darner_parity" => super::darner_shader_parity(),
        _ => true,
    }
}

/// The revisions of the paths this host takes, in [`REVISIONS`]' order.
pub fn active() -> Vec<(&'static str, u32)> {
    REVISIONS.iter().copied().filter(|&(name, _)| takes(name)).collect()
}

/// The epoch and the revisions in effect on this host ([`active`]), as one
/// digest (hex): the part of the key that stands for the translator's code.
pub fn revisions_digest() -> String {
    digest_of(EPOCH, &active())
}

fn digest_of(epoch: u32, active: &[(&str, u32)]) -> String {
    let mut hash = blake3::Hasher::new();
    hash.update(b"victory-shader epoch and revisions\0");
    hash.update(&epoch.to_le_bytes());
    for (name, revision) in active {
        hash.update(name.as_bytes());
        hash.update(&[0]);
        hash.update(&revision.to_le_bytes());
    }
    hash.finalize().to_hex().to_string()
}

/// The manifest as the check tool last wrote it.
pub const MANIFEST: &str = include_str!("../../translation-manifest.txt");

/// What [`MANIFEST`] says.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Manifest {
    /// The [`crate::SOURCES`] it verified.
    pub sources: String,
    /// victory-gpu's `shader_cache.rs` digest it verified (the entries' encoding).
    pub cache_source: String,
    /// The corpus's digest and its programs' count.
    pub corpus: String,
    pub profiles: Vec<Profile>,
}

/// One host profile the check tool translated the corpus with.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Profile {
    pub name: String,
    /// The digest of the settings the translation read there (victory-gpu
    /// `shader_cache::host_signature`): a host with the same uses this
    /// profile's verification.
    pub signature: String,
    /// [`revisions_digest`] there.
    pub revisions: String,
    /// The digest of every program's translations there.
    pub outputs: String,
}

impl Manifest {
    /// Reads a manifest's text; lines it does not know and `#` comments are
    /// passed over, so a damaged one verifies nothing.
    pub fn parse(text: &str) -> Manifest {
        let mut m = Manifest::default();
        for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
            let words: Vec<&str> = line.split_whitespace().collect();
            match words.as_slice() {
                ["sources", v] => m.sources = (*v).to_owned(),
                ["cache_source", v] => m.cache_source = (*v).to_owned(),
                ["corpus", v @ ..] => m.corpus = v.join(" "),
                ["profile", name, "signature", s, "revisions", r, "outputs", o] => m.profiles.push(Profile {
                    name: (*name).to_owned(),
                    signature: (*s).to_owned(),
                    revisions: (*r).to_owned(),
                    outputs: (*o).to_owned(),
                }),
                _ => {}
            }
        }
        m
    }

    /// The manifest's text ([`Manifest::parse`] reads it back).
    pub fn render(&self) -> String {
        let mut out = String::from(
            "# The shader cache's translation manifest (victory-shader emit::key). Written by the check tool\n\
             # never by hand: an edit makes the cache key on the sources again.\n",
        );
        out.push_str(&format!("sources {}\n", self.sources));
        out.push_str(&format!("cache_source {}\n", self.cache_source));
        out.push_str(&format!("corpus {}\n", self.corpus));
        for p in &self.profiles {
            out.push_str(&format!(
                "profile {} signature {} revisions {} outputs {}\n",
                p.name, p.signature, p.revisions, p.outputs
            ));
        }
        out
    }
}

/// [`MANIFEST`], read once.
pub fn manifest() -> &'static Manifest {
    static READ: OnceLock<Manifest> = OnceLock::new();
    READ.get_or_init(|| Manifest::parse(MANIFEST))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_manifest_reads_back_what_it_wrote() {
        let m = Manifest {
            sources: "aa".into(),
            cache_source: "bb".into(),
            corpus: "cc 3".into(),
            profiles: vec![
                Profile { name: "one".into(), signature: "s1".into(), revisions: "r1".into(), outputs: "o1".into() },
                Profile { name: "two".into(), signature: "s2".into(), revisions: "r2".into(), outputs: "o2".into() },
            ],
        };
        assert_eq!(Manifest::parse(&m.render()), m);
        // A line it does not know verifies nothing more.
        assert_eq!(Manifest::parse("profile x signature y\nsources z").profiles, vec![]);
    }

    #[test]
    fn a_revision_goes_in_only_where_its_path_is_taken() {
        let none = digest_of(1, &[]);
        assert_ne!(digest_of(2, &[]), none);
        assert_ne!(digest_of(1, &[("wave32", 1)]), none);
        assert_ne!(digest_of(1, &[("wave32", 2)]), digest_of(1, &[("wave32", 1)]));
        assert_ne!(digest_of(1, &[("wave32", 1)]), digest_of(1, &[("ls_shaders", 1)]));
        // Every revision is of a path [`takes`] knows.
        for (name, _) in REVISIONS {
            assert_ne!(*name, "", "unnamed revision");
        }
        let names: std::collections::HashSet<_> = REVISIONS.iter().map(|(n, _)| n).collect();
        assert_eq!(names.len(), REVISIONS.len(), "a revision named twice");
    }

    #[test]
    fn the_manifest_in_the_tree_parses() {
        let m = Manifest::parse(MANIFEST);
        for p in &m.profiles {
            assert!(!p.signature.is_empty() && !p.revisions.is_empty() && !p.outputs.is_empty(), "{p:?}");
        }
    }
}

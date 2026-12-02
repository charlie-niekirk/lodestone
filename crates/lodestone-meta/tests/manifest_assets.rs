//! Manifest and asset index parsing against trimmed real recordings.

mod common;

use common::fixture_bytes;
use lodestone_meta::{AssetIndex, VersionManifest, VersionType};

#[test]
fn manifest_parses() {
    let m = VersionManifest::parse(&fixture_bytes("version_manifest_v2.json")).expect("parses");
    assert_eq!(m.latest.release.as_str(), "26.3");
    assert_eq!(m.latest.snapshot.as_str(), "26.4-pre-3");

    let release = m.latest_release().expect("latest release listed");
    assert_eq!(release.kind, VersionType::Release);
    assert_eq!(release.sha1, "754b6bcf687e94523b96959bb4b55345144b4c70");
    assert_eq!(release.compliance_level, 1);
    assert!(release.url.ends_with("/26.3.json"));
    assert_eq!(release.release_time.year(), 2026);

    assert_eq!(
        m.latest_snapshot().map(|e| &e.kind),
        Some(&VersionType::Snapshot)
    );
    assert_eq!(m.find("1.7.10").map(|e| e.compliance_level), Some(0));
    assert_eq!(
        m.find("b1.7.3").map(|e| &e.kind),
        Some(&VersionType::OldBeta)
    );
    assert_eq!(
        m.find("a1.0.4").map(|e| &e.kind),
        Some(&VersionType::OldAlpha)
    );
    assert!(m.find("0.0.0").is_none());
}

#[test]
fn asset_index_parses() {
    let idx = AssetIndex::parse(&fixture_bytes("asset_index_34_trimmed.json")).expect("parses");
    assert_eq!(idx.objects.len(), 5);
    assert!(!idx.r#virtual && !idx.map_to_resources);
    let icon = &idx.objects["icons/icon_128x128.png"];
    assert_eq!(icon.size, 9101);
    assert_eq!(icon.path(), "b6/b62ca8ec10d07e6bf5ac8dae0c8c1d2e6a1e3356");
    assert_eq!(
        icon.url(),
        "https://resources.download.minecraft.net/b6/b62ca8ec10d07e6bf5ac8dae0c8c1d2e6a1e3356"
    );
    assert_eq!(idx.total_size(), 9101 + 625397 + 635867 + 19950 + 36376);
}

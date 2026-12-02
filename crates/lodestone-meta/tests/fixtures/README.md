# lodestone-meta fixtures

Recorded from Mojang's public metadata on 2026-12-02 (sha1 matches the manifest entry):

| File | Source |
| --- | --- |
| `1.7.10.json` | piston-meta `ed5d8789ed29872ea2ef1c348302b0c55e3f3468` (whole) |
| `1.12.2.json` | piston-meta `832d95b9f40699d4961394dcf6cf549e65f15dc5` (whole) |
| `1.16.5.json` | piston-meta `fba9f7833e858a1257d810d21a3a9e3c967f9077` (whole) |
| `1.20.1.json` | piston-meta `5b21f7a572f9cd36c765476d79bf5f75b7ad11a7` (whole) |
| `1.21.11.json` | piston-meta `2988a8ff8246ef562daea6e39ab74a3f6c9b798e` (whole; latest 1.21.x) |
| `26.3.json` | piston-meta `754b6bcf687e94523b96959bb4b55345144b4c70` (whole; newest release) |
| `version_manifest_v2.json` | `version_manifest_v2.json`, trimmed to 9 entries (all types) |
| `asset_index_34_trimmed.json` | asset index `34` (`68d5b466...`), trimmed to 5 objects |

Hand-written:

- `fabric-loader-0.16.14-1.20.1.json` follows the shape of Fabric Meta's
  `/v2/versions/loader/{game}/{loader}/profile/json` response (`+0000` timestamps, `url`-based
  libraries). Hashes are omitted on purpose: older Fabric profiles have none and must still work.
  PR-201 may replace it with a real recording.

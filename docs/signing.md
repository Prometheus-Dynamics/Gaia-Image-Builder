# Signing a slot bundle

A signing key never enters a build's sandbox, whether or not the step has
a network. No mount, variable or argument of a run holds it. The tool
writes the bundle unsigned, and Gaia signs it on the machine running the
build.

```toml
# The component whose tool writes the bundle:
[generate.bundle]
args = ["bundle", "--layout-of", "@source@/board.toml", "--payload", "@payload@",
        "--rootfs", "@rootfs@", "--verity-table", "@verity-table@",
        "--product", "@product@", "--version", "@version@", "--out", "@out@"]
signature = "lemnos-slot-bundle"
verify = ["bundle", "--verify", "@out@"]
verify_key_args = ["--pubkey", "@pubkey@"]
```

```toml
# The image's settings (slot-boot or slot-disk):
sign_key_env = "MY_SIGNING_KEY_FILE"     # the variable that names the key file
sign_key_id = "<64 hex digits>"          # SHA-256 of the public key
sign_pubkey_env = "MY_PUBKEY_FILE"       # its public half, for `verify`
```

- `signature` names the format Gaia makes. The one format is
  `lemnos-slot-bundle`: `slot.sig`, Lemnos's 108-byte record over
  `slot.json`, put right after `slot.json` in the bundle's tar. The bytes
  are the ones `lemnos-ctl bundle --key-file` writes with the same key.
- The key file is a raw Ed25519 seed (32 bytes, or 64 hex digits), readable
  by its owner only (0600 or 0400). Gaia reads it after the tool has
  written the bundle, checks its key id against `sign_key_id`, signs, and
  then runs `verify` with only the public half. Another key is refused,
  naming both ids. An error names the file and never holds its bytes.
- The step is keyed on `sign_key_id` and the format, never on the key. A
  kept bundle is not signed again, and its key is not read.
- `key_args` and `@key@` are refused: they would give the tool the key.
  Drop them and name the `signature` instead.

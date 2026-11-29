# A slot bundle, unsigned and signed, from lemnos-ctl

Made by `lemnos-ctl bundle` of Lemnos f84a02fc3a65927b785ec08cde3d36c49018fb2c
(Prometheus-Dynamics/Lemnos): its `service/ctl/tests/bundle.rs` fixture
(`made(.., false, false)`, the reference board, slot `a1`), written once
without `--key-file` (`unsigned.bundle`) and once with `--key-file` of the
seed `[7; 32]` (`signed.bundle`), Lemnos's documented test seed (key id
fe812c12f3ab4ce6ac5db69ac352f906cb1b11ef43fb33e252ef7ff552263889). Not a
real key.

- unsigned.bundle: 1260032 bytes, SHA-256
  01bc0235c70d6d7020ed535de2796c5e75bcdd1075abefc6f63492476dac0722
- signed.bundle: 1261056 bytes, SHA-256
  a81e61c5eb1fcb2a7335ab1d47b11c7666b3e78f4c7d9f3077efe8e93039ae0a

Gaia signs `unsigned.bundle` on the host with that seed and must get
`signed.bundle`, byte for byte: what the tool wrote when it held the key.

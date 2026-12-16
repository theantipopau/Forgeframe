# Commit history and hash mapping

All commits were rewritten to the project author and committer
(`Matthew Hurley <171001439+theantipopau@users.noreply.github.com>`) before
the first push. This table maps every old commit ID to its rewritten ID.
The old IDs below are kept only in this table for traceability; README.md and
the other docs use the new IDs.

| Old commit | New commit | Subject |
| --- | --- | --- |
| `c61e3ad6ddfebfd72339ec62367e1f6df62d73de` | `81cb9b5cd6118bb3735339449b4506f111b8b05a` | chore: set repository hygiene rules |
| `3080cfe6db2ebf04be88041f8de56c946cf032c2` | `b21c37decccaff43662e796f1d178c289c27ccb0` | feat(kernel): boot a freestanding x86_64 kernel on Limine |
| `f13569bb627076f66ee0480da0c0aff9a8e0a4c4` | `52dbc35fdfdcc71349fc6dfcbdd44e222c688106` | feat(boot): add the Limine entry and hash-pinned dependency fetch |
| `411e133a6251c0b7f02847fad608a6be77264813` | `716b93b6e829cb2385687267893b2a71d3bfd488` | feat(image): write the bootable image without xorriso or mtools |
| `3722da8897fe5303ca2a6adf9918d3ea4251c4b1` | `e7d809f1fa6e390e9a00fca13498872f10fbb452` | test: add the boot harness with a positive and negative control |
| `6de575c6b31c9dffd334033d49763fd45b840c14` | `1b66e8b075d71e7840997d38fd7ef768b41291c0` | docs: record the Milestone 0 decisions, pins and evidence |
| `ba78e8cf70883b8f4b3a1e348fec4627b6267478` | `3504c06b3edbb921ec72cb408c78938fda465c5a` | fix(kernel): report the base revision word, not the tag magic |
| `e0720393a9f8ac7970d91c2f934f47aa00926ecd` | `9399074c33080eeb1e8c25b956c832abc96d7cce` | fix(test): label the virtual machine as the guest |
| `eec3719dbc3fb5150e8ca1a2816d50105afdd443` | `f4fd0d2b68f3529028a165f67af04f60d0910930` | feat(kernel): deliver and report x86_64 exceptions |
| `795f28ffe9a1d4310eba3b84b24b12381cfb5fcc` | `1d6c7f58121aa1f52b4b909c556a6e9291590b08` | feat(kernel): allocate 4 KiB physical frames |
| `45469d7074094f8723b52596028a8b271231a38a` | `8ce98f4a16e186c7ecc38452e75d6a218423aa4c` | docs: record the app strategy and correct M1B |
| `0d4fcfa24ab14f3f2602065376f8515c2c93d6bd` | `392fc5fe845046533973010d4ac86804e0c0d873` | docs: pin the rustyfiles reference |
| `4ff0397a10257981e5a56ff37730ea817076ab65` | `388dc74674e46c1125d3552002948b8ddbc73fd6` | feat(kernel): build and switch to kernel-owned page tables |
| `78a8a1571ada3dfb626ae7e2de57ba73d9fbf8d2` | `05004e30a6bb738650d8f5f1c0fc7f7e8d885944` | docs(brand): add the brand assets and their README entry |
| `74a2b571b7b41d9821299ba82e95fa50174160d5` | `7ae17b999ef18db3696fe821d3547ff624ae5da2` | docs(brand): use the recut transparent marks |
| `5b503804ad687e3329e3d382f29ee97adce9062f` | `a7137c8f1c93c62abd9d8cdbe1f4a90f040a77d7` | feat(kernel): take the first timer interrupt from the 8259 PIC |
| `1c8c37ccc33de7c4ce7cca3f37ebd37ea25f125e` | `a0596d6a39ef9b05395d9652c50ab53b7c3bb63b` | feat(kernel): take the tick from the local APIC timer |
| `5157253c06355839654908b5295e4d446576c18a` | `fe9f2f89f60fcc2f8b2863e7ef7105272797d5c4` | feat(kernel): add guarded kernel stack and higher-half APIC mapping |
| `75266df066b742cc3c29c0cdab7d46a4ce79e660` | `a8bde0ddc11afceb4649067f0490834a44b2775e` | docs: add product charter and resource report |
| `8c744016dd6ca5fc1382b3c65ed7a4a5b3f1e214` | `3363380d7ebf74c48997fd9d80a119fcf7994fdd` | fix(kernel): tighten stack-overflow label and extend resource report |
| `175bec724b70e8e70c67d9621ab7468398a06be0` | `a36ee11b1bb8d4fc3af5a0affaee34a31c214143` | feat(kernel): add M1G kernel heap and complete milestone 1 |
| `26982da43ce5811c468df2f23e481d3e6ece1deb` | `8a53b369418b04f5c5033af39fb27d485f6720af` | feat(kernel): add M2A isolated user process |
| `8c63981fc1f252af78477686da7c7093023cebd6` | `89142965140b0d725d6161a03b5968e3599ae4b0` | feat(kernel): add M2B static ELF64 loader |
| `b96811b588493217bbcaf68fb6c603c9ffd764b0` | `57891c73127efa20fd5817d272a1fa4bf4d3f22f` | feat(kernel): add M2C preemptive scheduler and complete M2 |
| `6a23e7a3ace3183cce0f677a5c9e290eac2f0284` | `245bb0e38497e0ad3335036ab8753d59f09cf3f0` | docs: define Windows compatibility, server edition and M5-M8 roadmap |

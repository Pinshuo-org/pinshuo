# 0017 Wanxiang Backend Drops the C Shim; Rust Calls librime's Function Table Directly

Status: Accepted (2026-12-08). Takes the lowest-risk row in the "Scope" table of ADR 0016. Replaces the "thin C shim, no hand-written struct layout" approach of ADR 0010; the rest stands.

## Context

ADR 0010 used 132 lines of C (`csrc/pw_rime.c`) to wrap the function table returned by `rime_get_api()`, on the grounds that the struct layouts are guaranteed by the system's `rime_api.h` and so are not hand-written in Rust. The cost was that the build needed a C compiler and the `cc` crate, and the repository had one more language.

## Decision

1. **Delete `csrc/pw_rime.c` and the `cc` build dependency; `src/rime.rs` declares librime's C structs directly and calls through the function table.** librime's `.so` exports only a few symbols such as `rime_get_api`; the old flat functions (such as `RimeSetup`) are not exported, so the field order of `RimeApi` must be declared. Declare only up to the last field used (`candidate_list_end`); unused slots are filled with placeholder function pointers.
2. **Do not use bindgen.** It requires libclang, which would have to be installed in both the container and the host, and it slows the build; only 7 structs and 18 functions need binding.
3. **Hand-written layout relies on three lines of defense, not on the header:**
   - Runtime: the table returned by `rime_get_api()` carries its own `data_size`. If it is shorter than the prefix we declare, startup is refused (reporting "librime initialization failed"), so nothing is read out of bounds.
   - Unit tests (`rime::real::layout`): the offset of each field used and the struct size are compared against the values measured with C's `offsetof` and `sizeof` on `rime_api.h` from Fedora 45 (librime 1.16). This runs only on 64-bit.
   - The real librime tests in the container (`tests/real_rime.rs`, `real_rime_cap.rs`) go through every function used.
4. **The "is there an engine" decision in `build.rs` is unchanged:** if `rime_api.h` is found, it links `librime` and enables `cfg(pinshuo_rime)`; otherwise it builds in engine-less mode. The header no longer takes part in compilation; it serves only as the marker that `librime-devel` is installed (the `librime.so` symlink needed for linking comes with the devel package).

## Consequences

- This backend has no C code any more; the `gcc` in the `Containerfile` is only the Rust linker.
- **The layout is no longer guaranteed by a header.** If librime is upgraded and fields are inserted into the `RimeApi` prefix or their types change, compilation will not report an error. The runtime check (which covers only the table getting shorter) and the real librime tests protect it (they can detect misaligned function pointers, because the result is a crash or wrong behavior). The offset tests use fixed numbers and do not compare against a new header themselves, so after upgrading librime they must be measured again (see `backends/wanxiang/README.md`).
- The 32-bit target has not been measured, and the offset tests run only on 64-bit; this backend runs only in x86_64 containers.
- Nothing else changed: a mutex still serializes all calls, pinyin and candidates still do not appear in logs, and librime is started only once per process.

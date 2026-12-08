# 0017 万象后端去掉 C 垫片,Rust 直接调 librime 的函数表

状态:已接受(2026-12-08)。接 0016"范围"表里风险最低的一行。取代 0010 里"薄 C 垫片、不手写结构体布局"的做法,其余照旧。

## 背景

0010 用 132 行 C(`csrc/pw_rime.c`)包住 `rime_get_api()` 返回的函数表,理由是结构体布局由系统的 `rime_api.h` 保证,Rust 里不手写。代价是构建要有 C 编译器和 `cc` crate,仓库里多一门语言。

## 决定

1. **删掉 `csrc/pw_rime.c` 和 `cc` 构建依赖,`src/rime.rs` 直接声明 librime 的 C 结构体并调函数表。** librime 的 `.so` 只导出 `rime_get_api` 等几个符号,旧式的平铺函数(`RimeSetup` 之类)不导出,所以必须声明 `RimeApi` 的字段顺序。只声明到最后一个用到的字段(`candidate_list_end`),没用到的槽用占位函数指针。
2. **不用 bindgen。** 它要 libclang,容器和宿主机都得多装,构建也变慢;要绑定的只有 7 个结构体和 18 个函数。
3. **手写布局靠三道防线,而不是靠头文件:**
   - 运行时:`rime_get_api()` 返回的表自带 `data_size`。比我们声明的前缀短就拒绝启动(报"librime 初始化失败"),不会读越界。
   - 单元测试(`rime::real::layout`):把每个用到的字段的偏移和结构体大小,对照用 C 的 `offsetof`、`sizeof` 在 Fedora 45 的 `rime_api.h`(librime 1.16)上量出的数。只在 64 位上跑。
   - 容器里的真实 librime 测试(`tests/real_rime.rs`、`real_rime_cap.rs`)走过用到的每一个函数。
4. **`build.rs` 的"有没有引擎"判断不变:** 找到 `rime_api.h` 就链接 `librime` 并打开 `cfg(pinshuo_rime)`,否则以无引擎方式构建。头文件不再参与编译,只当作"装了 librime-devel"的标志(链接要的 `librime.so` 符号链接随 devel 包来)。

## 后果

- 仓库里这个后端没有 C 代码了;`Containerfile` 里的 `gcc` 只是 Rust 的链接器。
- **布局不再由头文件保证。** librime 升级时如果往 `RimeApi` 前缀里插字段、改字段类型,编译不会报错;靠上面的运行时检查(只管表变短)和真实 librime 测试(能发现函数指针错位,因为会崩溃或行为不对)。偏移测试是固定数字,不会自己对照新头文件,升级 librime 后要重新量一次(见 `backends/wanxiang/README.md`)。
- 32 位目标没有量过,偏移测试只在 64 位上跑;这个后端只在 x86_64 的容器里运行。
- 其余没有变:互斥锁串行所有调用、日志里不出现拼音和候选、librime 在进程里只启动一次。

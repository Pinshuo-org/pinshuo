# 0019 搜狗拦截库改用 Rust,淘汰其 C++ 实现

状态:已接受(2026-12-08)。接 0016"范围"表里的 `backends/sogou/shim` 一行。

## 背景

`backends/sogou/shim/qtext.cpp`(55 行 C++)是 `LD_PRELOAD` 拦截库:覆盖 `QPainter::drawText(const QRect&, int, const QString&, QRect*)`,把搜狗服务进程画出的每段文字追加进日志,后端桥接从日志里读预编辑和候选。它要 `g++` 和 Qt 5 头文件,所以在搜狗运行时镜像里单独起一个构建阶段。

0016 评估它"Rust 能做但很别扭"。实际做了之后:不别扭。

## 决定

1. **改成 Rust cdylib**:新 crate `backends/sogou/shim`(包名 `pinshuo-sogou-qtext`,库名 `pinshuo_qtext`,产物 `libpinshuo_qtext.so`,镜像里改名为 `libpinshuo-qtext.so`,路径不变)。
2. **为什么能做:** Itanium ABI 里 C++ 成员函数就是普通函数,`this` 是第一个参数,引用是指针。用 `#[export_name = "_ZN8QPainter8drawTextERK5QRectiRK7QStringPS0_"]` 导出同名符号即可替换;真函数用 `dlsym(RTLD_NEXT, 同一个名字)` 取。不需要 Qt 头文件,也不需要 C++ 编译器。
3. **代价是写死 Qt 5 的两个内存布局:** `QRect` 是四个 `int`(左、上、右、下,含);`QString` 是一个指向 `QArrayData` 的指针,头里 `size` 在偏移 4,`offset` 在偏移 16,数据在 `头部地址 + offset`。这两个在 Qt 5 全系列里稳定;Qt 6 的 `QString` 布局不同(`QArrayDataPointer`),本库只用于搜狗用的 Qt 5.12。
4. **构建并入后端的 Rust 阶段**(`rust:1-bullseye`,glibc 2.31,与运行时镜像一致),不再需要运行时镜像里的 `g++`、`pkg-config`、`qtbase5-dev`。
5. **日志格式不变**(时间、指针、x、y、w、h、百分号编码的文字),桥接 `container_bridge.py` 没有改逻辑。百分号编码按 `QByteArray::toPercentEncoding()` 的默认行为实现。
6. **被注入的进程里不能出事:** 所有记日志的代码包在 `catch_unwind` 里,无论如何都转调真函数。

## 验证

- 单元测试(5 个):百分号编码、行格式、UTF-16 代理对、按 Qt 5 布局手工搭一个 `QString` 并读出、空串和空指针。
- 真实搜狗(`backends/sogou/tests/smoke-real-sogou.sh`,容器里真实的 fcitx4 加搜狗 4.2.1.145):C++ 垫片的镜像通过,最慢一次请求 356 ms;Rust 垫片的镜像通过,最慢 364 ms。
- 断言能失败:同一个 Rust 镜像里把垫片路径指向不存在的文件,同一个冒烟测试失败。

## 没有验证的

- 候选里有不成对代理项(损坏的 UTF-16)时,Qt 的 `toUtf8()` 换成 `?`,本库换成 U+FFFD。只在文字本身损坏时才有差别,没有实际遇到。
- 其他 Qt 5 小版本(不是 5.12)没有试;布局在 Qt 5 内没变过,但没有逐个核对。
- 单行日志限长 2047 字节与旧实现一致,截断路径只有单元测试没有覆盖(没有写专门的用例)。

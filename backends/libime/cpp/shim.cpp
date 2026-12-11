// 拼说 libime 后端的 C++ 薄壳。libime 只有 C++ 接口,这里把拼说需要的几个操作包成 C 函数,Rust 一侧用 FFI 调。
// 所有函数都不让 C++ 异常越过边界:出错返回空指针或假。字符串输出到调用方给的缓冲区,返回需要的字节数(不含结尾 0);
// 缓冲区不够时只写能放下的部分,调用方按返回值重试。
// 隐私:这里不写任何日志,预编辑、候选和上屏文字不离开调用方给的缓冲区。
// 许可证:链接 libime(LGPL-2.1-or-later),动态链接。

#include <libime/core/userlanguagemodel.h>
#include <libime/pinyin/pinyincontext.h>
#include <libime/pinyin/pinyindictionary.h>
#include <libime/pinyin/pinyinime.h>

#include <cstddef>
#include <cstring>
#include <exception>
#include <memory>
#include <string>
#include <utility>

using libime::PinyinContext;
using libime::PinyinDictFormat;
using libime::PinyinDictionary;
using libime::PinyinIME;
using libime::PinyinPreeditMode;
using libime::UserLanguageModel;

namespace {

size_t put(const std::string &s, char *buf, size_t cap) {
    if (buf != nullptr && cap > 0) {
        const size_t n = s.size() < cap ? s.size() : cap;
        std::memcpy(buf, s.data(), n);
    }
    return s.size();
}

} // namespace

extern "C" {

// 载入系统词库和语言模型,建共享的 PinyinIME。失败返回空指针。
void *pshm_ime_new(const char *dict_path, const char *lm_path) {
    try {
        auto dict = std::make_unique<PinyinDictionary>();
        dict->load(PinyinDictionary::SystemDict, dict_path, PinyinDictFormat::Binary);
        auto model = std::make_unique<UserLanguageModel>(lm_path);
        auto *ime = new PinyinIME(std::move(dict), std::move(model));
        // 预编辑用"拼音分词"形式(ni hao),协议层把空格换成撇号。
        ime->setPreeditMode(PinyinPreeditMode::Pinyin);
        return ime;
    } catch (...) {
        return nullptr;
    }
}

void pshm_ime_free(void *ime) { delete static_cast<PinyinIME *>(ime); }

void *pshm_ctx_new(void *ime) {
    try {
        return new PinyinContext(static_cast<PinyinIME *>(ime));
    } catch (...) {
        return nullptr;
    }
}

void pshm_ctx_free(void *ctx) { delete static_cast<PinyinContext *>(ctx); }

// 输入一段小写字母。返回是否被接受。
bool pshm_ctx_type(void *ctx, const char *s, size_t len) {
    try {
        return static_cast<PinyinContext *>(ctx)->type(s, len);
    } catch (...) {
        return false;
    }
}

// 退格:删掉光标前一个字符;已选的部分先撤销(libime 的 cancelTill)。返回是否有变化。
bool pshm_ctx_backspace(void *ctx) {
    try {
        auto *c = static_cast<PinyinContext *>(ctx);
        if (c->empty()) {
            return false;
        }
        if (c->selected() || c->selectedLength() > 0) {
            // 撤销最后一次选词。
            c->cancel();
            return true;
        }
        c->backspace();
        return true;
    } catch (...) {
        return false;
    }
}

void pshm_ctx_clear(void *ctx) {
    try {
        static_cast<PinyinContext *>(ctx)->clear();
    } catch (...) {
    }
}

bool pshm_ctx_empty(void *ctx) { return static_cast<PinyinContext *>(ctx)->empty(); }

// 预编辑(已选文字加剩余拼音,拼音按音节以空格分开)。光标是 UTF-8 字节偏移。
size_t pshm_ctx_preedit(void *ctx, char *buf, size_t cap, size_t *cursor) {
    try {
        auto [text, pos] = static_cast<PinyinContext *>(ctx)->preeditWithCursor();
        if (cursor != nullptr) {
            *cursor = pos;
        }
        return put(text, buf, cap);
    } catch (...) {
        return 0;
    }
}

// 预编辑开头已选文字的字节数。
size_t pshm_ctx_selected_len(void *ctx) {
    try {
        return static_cast<PinyinContext *>(ctx)->selectedSentence().size();
    } catch (...) {
        return 0;
    }
}

size_t pshm_ctx_candidate_count(void *ctx) {
    try {
        return static_cast<PinyinContext *>(ctx)->candidates().size();
    } catch (...) {
        return 0;
    }
}

size_t pshm_ctx_candidate(void *ctx, size_t index, char *buf, size_t cap) {
    try {
        const auto &list = static_cast<PinyinContext *>(ctx)->candidates();
        if (index >= list.size()) {
            return 0;
        }
        return put(list[index].toString(), buf, cap);
    } catch (...) {
        return 0;
    }
}

// 选第 index 个候选。选完整段时把"已选文字全部"写到 commit(返回需要的字节数),并学习、清空;
// 没选完时返回 0,已选部分留在上下文里。无效下标返回 SIZE_MAX。
size_t pshm_ctx_select(void *ctx, size_t index, char *commit, size_t cap) {
    try {
        auto *c = static_cast<PinyinContext *>(ctx);
        if (index >= c->candidates().size()) {
            return static_cast<size_t>(-1);
        }
        c->select(index);
        if (!c->selected()) {
            return 0;
        }
        const std::string text = c->selectedSentence();
        c->learn();
        c->clear();
        return put(text, commit, cap);
    } catch (...) {
        return static_cast<size_t>(-1);
    }
}

} // extern "C"

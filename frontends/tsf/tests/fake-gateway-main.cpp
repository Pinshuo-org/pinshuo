// 独立的假 Gateway,给桌面测试用:监听 127.0.0.1 的临时端口,把地址写进第一个参数指定的文件,然后一直运行到被结束。
// 预置脚本:输入 n i h a o 依次得到预编辑 n、ni、nih、niha、nihao 和一页候选,数字 1 选第一个("你好"上屏)。可重复三轮。
#include <windows.h>

#include <fstream>
#include <iostream>
#include <string>
#include <vector>

#include "fake-gateway.h"

namespace pb = pinshuo::client::v1;
using pinshuo::test::Scripted;

int main(int argc, char **argv) {
    auto gw = pinshuo::test::FakeGateway::StartLoopback();
    if (!gw) {
        std::cerr << "fake gateway did not start\n";
        return 1;
    }
    constexpr int kRounds = 3;
    for (int round = 0; round < kRounds; ++round) {
        {
            Scripted<pb::OpenSessionResponse> item;
            item.response.mutable_result()->set_session_id("desktop-" + std::to_string(round));
            item.response.mutable_result()->set_protocol_version(1);
            gw->openSession.push(std::move(item));
        }
        const std::string word = "nihao";
        for (size_t i = 1; i <= word.size(); ++i) {
            Scripted<pb::PinyinKeyResponse> item;
            auto *res = item.response.mutable_result();
            const std::string preedit = word.substr(0, i);
            res->set_code(pb::PINYIN_OUTCOME_COMPOSING);
            res->set_preedit(preedit);
            res->set_cursor(static_cast<uint32_t>(preedit.size()));
            auto *page = res->mutable_page();
            page->set_snapshot(i);
            page->set_page_index(0);
            page->set_page_count(1);
            page->set_page_size(5);
            const std::vector<std::string> texts = {"你好", "你", "尼", "泥", "拟"};
            page->set_total(static_cast<uint32_t>(texts.size()));
            for (const auto &t : texts) page->add_texts(t);
            gw->pinyinKey.push(std::move(item));
        }
        {
            Scripted<pb::PinyinSelectResponse> item;
            auto *res = item.response.mutable_result();
            res->set_code(pb::PINYIN_OUTCOME_COMMITTED);
            res->set_commit_text("你好");
            gw->pinyinSelect.push(std::move(item));
        }
        {
            Scripted<pb::PinyinResetResponse> item;
            item.response.mutable_result();
            gw->pinyinReset.push(std::move(item));
        }
        {
            Scripted<pb::CloseSessionResponse> item;
            item.response.mutable_result();
            gw->closeSession.push(std::move(item));
        }
    }
    if (argc > 1) {
        std::ofstream out(argv[1], std::ios::binary | std::ios::trunc);
        out << gw->target();
    }
    std::cout << "listening " << gw->target() << std::endl;
    Sleep(INFINITE);
    return 0;
}

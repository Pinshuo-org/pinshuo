// 拼说 TSF 文本服务的标识。CLSID 与语言配置 GUID 一旦发布就不能改(用户的输入法列表按它们记)。
#pragma once

#include <initguid.h>

// {6142A2BE-64F5-45BE-A3CD-5FECF13B9457}
DEFINE_GUID(CLSID_PinshuoTextService, 0x6142a2be, 0x64f5, 0x45be, 0xa3, 0xcd, 0x5f, 0xec, 0xf1, 0x3b, 0x94, 0x57);
// {93B0ACEC-5730-439B-B33B-4B218947F429}
DEFINE_GUID(GUID_PinshuoProfile, 0x93b0acec, 0x5730, 0x439b, 0xb3, 0x3b, 0x4b, 0x21, 0x89, 0x47, 0xf4, 0x29);

// 简体中文(中国)。
constexpr unsigned short kPinshuoLangId = 0x0804;

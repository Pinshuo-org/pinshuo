/* librime 的薄垫片:把 RimeApi 结构体里的函数指针包成普通的 C 函数,Rust 一侧只用简单类型。
 * 结构体布局由真实的 rime_api.h 保证,不在 Rust 里手写。
 *
 * 隐私:这里不写任何日志。拼音和候选文字只经过返回值交给调用方。
 * 线程:librime 的会话接口不保证并发安全,调用方(src/rime.rs)用一把锁把所有调用串起来。 */
#include <rime_api.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

typedef struct {
  char* preedit;  /* 预编辑,UTF-8,调用方用 pw_free 释放;可能为 NULL */
  int cursor;     /* 光标位置,字节偏移 */
  int sel_start;  /* 预编辑开头已选定文字的字节数(部分选词之后),否则 0 */
  int page_size;  /* 方案里的页大小 */
  int composing;  /* 组合是否非空 */
} pw_context;

int pw_init(const char* shared_dir, const char* user_dir, const char* log_dir, int min_log_level) {
  RimeApi* api = rime_get_api();
  if (!api) return -1;
  RIME_STRUCT(RimeTraits, traits);
  traits.shared_data_dir = shared_dir;
  traits.user_data_dir = user_dir;
  traits.log_dir = log_dir;
  traits.min_log_level = min_log_level;
  traits.app_name = "rime.pinshuo-wanxiang";
  traits.distribution_name = "Pinshuo";
  traits.distribution_code_name = "pinshuo-wanxiang";
  traits.distribution_version = "0.1";
  api->setup(&traits);
  api->initialize(&traits);
  return 0;
}

/* 部署(编译方案和词典)。需要部署时阻塞到完成,返回 1;已是最新返回 0。 */
int pw_deploy(int full_check) {
  RimeApi* api = rime_get_api();
  if (!api) return -1;
  if (api->start_maintenance(full_check ? True : False)) {
    api->join_maintenance_thread();
    return 1;
  }
  return 0;
}

/* 新建会话并选定方案。失败返回 0(会话已销毁)。 */
uintptr_t pw_session_create(const char* schema_id) {
  RimeApi* api = rime_get_api();
  RimeSessionId id = api->create_session();
  if (!id) return 0;
  if (schema_id && !api->select_schema(id, schema_id)) {
    api->destroy_session(id);
    return 0;
  }
  return (uintptr_t)id;
}

void pw_session_destroy(uintptr_t id) { rime_get_api()->destroy_session((RimeSessionId)id); }

int pw_process_key(uintptr_t id, int keycode, int mask) {
  return rime_get_api()->process_key((RimeSessionId)id, keycode, mask) ? 1 : 0;
}

/* 取走已上屏的文字。没有时返回 NULL;有时返回 malloc 出来的字符串,用 pw_free 释放。 */
char* pw_take_commit(uintptr_t id) {
  RimeApi* api = rime_get_api();
  RIME_STRUCT(RimeCommit, commit);
  if (!api->get_commit((RimeSessionId)id, &commit)) return NULL;
  char* out = commit.text ? strdup(commit.text) : NULL;
  api->free_commit(&commit);
  return out;
}

int pw_context_get(uintptr_t id, pw_context* out) {
  RimeApi* api = rime_get_api();
  RIME_STRUCT(RimeContext, ctx);
  memset(out, 0, sizeof(*out));
  if (!api->get_context((RimeSessionId)id, &ctx)) return 0;
  out->preedit = ctx.composition.preedit ? strdup(ctx.composition.preedit) : NULL;
  out->cursor = ctx.composition.cursor_pos;
  out->sel_start = ctx.composition.sel_start;
  out->page_size = ctx.menu.page_size;
  out->composing = ctx.composition.length > 0;
  api->free_context(&ctx);
  return 1;
}

/* 取全部候选(最多 max 个)。返回个数;*buf 是 malloc 出来的、依次相接的 NUL 结尾字符串,用 pw_free 释放。 */
int pw_candidates(uintptr_t id, int max, char** buf, size_t* len) {
  RimeApi* api = rime_get_api();
  RimeCandidateListIterator it;
  memset(&it, 0, sizeof(it));
  *buf = NULL;
  *len = 0;
  if (!api->candidate_list_begin((RimeSessionId)id, &it)) return 0;
  size_t cap = 256, used = 0;
  char* data = (char*)malloc(cap);
  int n = 0;
  while (n < max && api->candidate_list_next(&it)) {
    const char* text = it.candidate.text ? it.candidate.text : "";
    size_t need = strlen(text) + 1;
    if (used + need > cap) {
      while (used + need > cap) cap *= 2;
      char* grown = (char*)realloc(data, cap);
      if (!grown) {
        free(data);
        api->candidate_list_end(&it);
        return -1;
      }
      data = grown;
    }
    memcpy(data + used, text, need);
    used += need;
    n++;
  }
  api->candidate_list_end(&it);
  *buf = data;
  *len = used;
  return n;
}

/* 选全表里的第 index 个候选。选中后 librime 会上屏,或把它留在组合里等剩余部分。 */
int pw_select(uintptr_t id, size_t index) {
  return rime_get_api()->select_candidate((RimeSessionId)id, index) ? 1 : 0;
}

void pw_clear(uintptr_t id) { rime_get_api()->clear_composition((RimeSessionId)id); }

void pw_free(void* p) { free(p); }

void pw_finalize(void) { rime_get_api()->finalize(); }

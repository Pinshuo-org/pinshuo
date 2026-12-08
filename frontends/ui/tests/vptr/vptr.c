// 测试用的常驻虚拟指针:无头 sway 没有输入设备,座位没有指针能力,客户端拿不到 wl_pointer。
// 这个程序通过 wlr-virtual-pointer 加一个常驻的指针设备,从标准输入读命令:
//   abs <x> <y>   按布局坐标移动(<w> <h> 是启动参数里给的布局总大小)
//   down | up     按下、松开左键
//   quit
// 启动后在标准输出打印一行 ready。
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <time.h>
#include <wayland-client.h>
#include "wlr-virtual-pointer-unstable-v1-client-protocol.h"

static struct wl_seat *seat;
static struct zwlr_virtual_pointer_manager_v1 *manager;

static void global(void *data, struct wl_registry *r, uint32_t name, const char *iface, uint32_t version) {
    if (!strcmp(iface, "wl_seat") && !seat) seat = wl_registry_bind(r, name, &wl_seat_interface, 1);
    else if (!strcmp(iface, "zwlr_virtual_pointer_manager_v1")) manager = wl_registry_bind(r, name, &zwlr_virtual_pointer_manager_v1_interface, 1);
}
static void global_remove(void *data, struct wl_registry *r, uint32_t name) {}
static const struct wl_registry_listener listener = {global, global_remove};

static uint32_t now(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint32_t)(ts.tv_sec * 1000 + ts.tv_nsec / 1000000);
}

int main(int argc, char **argv) {
    if (argc != 3) return 2;
    unsigned w = (unsigned)atoi(argv[1]), h = (unsigned)atoi(argv[2]);
    struct wl_display *display = wl_display_connect(NULL);
    if (!display) { fprintf(stderr, "vptr: 连不上合成器\n"); return 1; }
    struct wl_registry *registry = wl_display_get_registry(display);
    wl_registry_add_listener(registry, &listener, NULL);
    wl_display_roundtrip(display);
    if (!seat || !manager) { fprintf(stderr, "vptr: 合成器没有 wl_seat 或 wlr-virtual-pointer\n"); return 1; }
    struct zwlr_virtual_pointer_v1 *ptr = zwlr_virtual_pointer_manager_v1_create_virtual_pointer(manager, seat);
    wl_display_roundtrip(display);
    printf("ready\n");
    fflush(stdout);
    char line[128];
    while (fgets(line, sizeof line, stdin)) {
        unsigned x, y;
        if (sscanf(line, "abs %u %u", &x, &y) == 2) {
            zwlr_virtual_pointer_v1_motion_absolute(ptr, now(), x, y, w, h);
            zwlr_virtual_pointer_v1_frame(ptr);
        } else if (!strncmp(line, "down", 4)) {
            zwlr_virtual_pointer_v1_button(ptr, now(), 0x110, 1);
            zwlr_virtual_pointer_v1_frame(ptr);
        } else if (!strncmp(line, "up", 2)) {
            zwlr_virtual_pointer_v1_button(ptr, now(), 0x110, 0);
            zwlr_virtual_pointer_v1_frame(ptr);
        } else if (!strncmp(line, "quit", 4)) {
            break;
        }
        wl_display_roundtrip(display);
    }
    zwlr_virtual_pointer_v1_destroy(ptr);
    wl_display_roundtrip(display);
    return 0;
}

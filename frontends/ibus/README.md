# IBus 前端

决策 0004:IBus 以引擎为单位,拼音与语音在同一个引擎进程里。**目前只有一个最小引擎试验**,真正的引擎(接 Gateway、拼音、语音)还没有写。

## `experiment/`:按键分发试验

验证决策 0004 里"IBus 上语音不能全局"这个判断,以及直通引擎不会吞掉正常输入。一个什么都不改的引擎 `pinshuo-voice-exp`(收到的键写日志后返回"未处理",F12 上屏"语音"),在容器里的真实 `ibus-daemon` 下,由一个扮演两个应用的客户端检查它收到了什么。不连 Gateway,没有语音。

```
bash frontends/ibus/experiment/run-in-container.sh
```

容器里临时起 `ibus-daemon`(`dbus-run-session` 提供会话总线),引擎按 `pinshuo-exp.xml` 由守护进程启动;不碰宿主的桌面会话。结果见决策 0004 的"实现与验证结果"。

| 文件 | 作用 |
| --- | --- |
| `engine.c` | 直通引擎;`--ibus` 时由守护进程按组件文件启动 |
| `pinshuo-exp.xml` | IBus 组件描述 |
| `client.c` | 试验客户端:两个输入上下文,切换全局引擎,检查引擎收到的键和上屏 |
| `Containerfile`、`run-in-container.sh` | 镜像(fedora:45,`ibus`、`ibus-devel`)和运行脚本 |

退出码:全部检查通过返回 0,有失败返回 1。

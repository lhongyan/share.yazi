# share.yazi

[Yazi](https://github.com/sxyazi/yazi) 插件：在局域网内一键分享选中的文件/文件夹，URL 自动复制到剪贴板，手机或其他电脑直接用浏览器下载。

服务端与管理面板用 **Rust 纯 `std`（零第三方 crate）** 实现，编译为单个原生二进制；Lua 只负责选文件、调用接口、挂起/恢复 yazi 界面。不依赖 Python、Node、fzf。

## 特性

- **选中即分享**：支持多选文件/目录（未多选时分享光标悬停项），生成随机 URL 并写入剪贴板
- **在 yazi 内部运行的 TUI 面板**：基于官方 `fzf`/`zoxide` 同款 `ui.hide()` 机制，把终端交给面板进程，退出后自动恢复 yazi 界面，**不新开窗口**；可查看所有分享、再次复制链接、单独取消某项分享
- **断点续传**：完整支持 HTTP `Range`（`bytes=start-end`、`bytes=start-`、`bytes=-suffix`），返回 `206 Partial Content` 和 `Content-Range`，支持 `HEAD` 与 `Accept-Ranges`；下载中断后可用 `curl -C -` 或 aria2 等工具续传
- **多线程下载**：服务端按连接分配线程并发处理分块请求，支持 aria2 等多连接下载器加速（如 `aria2c -x16 -s16 "<分享URL>"`），也支持手机/电脑多设备同时下载
- **安全边界**：
  - 每个分享对应 32 位十六进制随机 token（128 bit），URL 形如 `http://<IP>:<端口>/<token>`；修改 URL 中的 token 只会得到 404，且没有公开列表页可枚举分享
  - 文件分享只允许访问根 URL，带子路径一律 404
  - 目录分享先解码并拒绝 `..` 等路径穿越段，再对真实路径（`canonicalize`）做分享根目录前缀校验，**符号链接指向根目录之外会被 403 拒绝**
  - 所有文件请求只读，非 GET/HEAD/POST 一律 405
  - 管理接口 `/-/api/*` 同时校验 **来源 IP 必须是回环地址（127.0.0.1 等）** 和 64 位十六进制 `X-Admin-Token` 头，局域网其他机器无法查看或篡改你的分享列表
- **自动失效与手动停止**：服务不随系统启动、不驻留后台开机项，关机或重启后共享自然消失；支持一键停止全部或面板内取消单个分享；正常退出时自动删除状态文件
- **低资源占用**：服务端空闲 CPU 约 0%（仅 200ms 间隔非阻塞 accept 空转），RSS 约 4 MB；二进制约 570 KB

## 依赖

- 运行：`curl`（仅插件 Lua 侧调用本机管理接口用）、`setsid`（util-linux，Linux 发行版自带）
- 面板内复制到系统剪贴板：Linux X11 用 `xclip`、Wayland 用 `wl-copy`、macOS 用 `pbcopy`（若复制失败，面板底部会直接显示完整 URL 供手动复制）
- 跨平台或自行编译：Rust（1.80+，纯标准库离线即可编译，不需要 crates.io 联网）

## 安装

仓库已附带 Linux x86_64 预编译二进制 `bin/share-yazi`，安装后即可直接使用：

```bash
ya pkg add lhongyan/share
```

或手动克隆：

```bash
git clone https://github.com/lhongyan/share.yazi ~/.config/yazi/plugins/share.yazi
```

**其他平台 / 架构或想自行编译**（Rust 标准库实现，无需拉取第三方依赖）：

```bash
cd ~/.config/yazi/plugins/share.yazi
cargo build --release
rm -f bin/share-yazi
cp target/release/share-yazi bin/share-yazi
```

## 配置键位

`~/.config/yazi/keymap.toml`：

```toml
[[mgr.prepend_keymap]]
on   = [ ",", "s" ]
run  = "plugin share"
desc = "局域网分享选中文件/目录"

[[mgr.prepend_keymap]]
on   = [ ",", "l" ]
run  = "plugin share panel"
desc = "分享面板（查看/复制/取消分享）"

[[mgr.prepend_keymap]]
on   = [ ",", "x" ]
run  = "plugin share stop"
desc = "停止全部分享"
```

## 使用

| 操作 | 按键 |
| --- | --- |
| 分享选中（可多选）或悬停的文件/目录，URL 写入剪贴板 | `,s` |
| 打开分享面板（在 yazi 界面内） | `,l` |
| 停止全部分享（服务端随之退出） | `,x` |

面板内按键：

| 按键 | 作用 |
| --- | --- |
| `↑` / `↓` 或 `k` / `j` | 上下移动选择 |
| `Enter` | 复制当前分享链接到剪贴板 |
| `d` 或 `Ctrl-x` | 取消当前项的分享（URL 立即失效） |
| `q` / `Esc` / `Ctrl-C` | 关闭面板，回到 yazi |

## 使用建议

- 让对方用 `curl -C - -O <URL>` 断点续传，或用 `aria2c -x16 -s16 <URL>` 多线程下载（文件分享 URL 直接对应文件内容）。
- 目录分享打开后是一个带大小标注的网页列表，文件名含中文、空格也能正常浏览与下载；点击文件名旁的 `[下载]`（即加 `?download=1`）可强制作为附件保存，普通点击则按 MIME 类型内联打开（适合在线看图片/PDF/视频，视频支持拖动进度条）。
- 同一局域网内任何拿到 URL 的人都能下载对应文件，且 HTTP 为明文传输，请勿用于分享敏感资料；用完可按 `,x` 立即关闭服务。

## 实现原理

- `main.lua`：取 `cx.active` 选中项（或悬停项），通过 `setsid -f bin/share-yazi serve` 启动服务端，轮询 `/-/api/ping`（最长约 2.5 秒）确认就绪后调用 `/-/api/add`，用 `ya.clipboard()` 写入剪贴板（失败回退 xclip/wl-copy）。面板通过 `ui.hide()` 挂起 yazi 界面后，以 `stdin/stdout/stderr = INHERIT` 直接运行 `bin/share-yazi panel`，结束后 `permit:drop()` 恢复。
- `src/main.rs`：
  - `serve` 子命令：绑定 `0.0.0.0` 随机端口，纯 `std` 解析 HTTP/1.1，为每个连接开轻量线程流式发送文件（64 KB 缓冲，支持大文件和 Range）；跳过 `getfqdn` 避免慢 DNS 环境下反查 IP 卡 10 秒的问题。状态保存在 `~/.local/state/share.yazi/state.json`（权限 `0600`），收到 `SIGINT`/`SIGTERM` 或 `/shutdown` 请求时退出并删除。
  - `panel` 子命令：通过回环管理 API 拉取分享列表，在 alternate screen 中绘制终端界面，读取键盘事件完成复制/取消操作。

## License

MIT

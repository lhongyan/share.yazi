# share.yazi

[Yazi](https://github.com/sxyazi/yazi) 插件：在局域网内一键分享选中的文件/文件夹，URL 自动复制到剪贴板，手机或其他电脑直接用浏览器下载。

服务端与剪贴板辅助组件用 **Rust 纯 `std`（零第三方 crate）** 实现，编译为单个原生二进制；面板是 **Lua 实现的非挂起悬浮 TUI**，叠加在 yazi 界面上。不依赖 Python、Node、fzf。

## 特性

- **选中即分享**：支持多选文件/目录（未多选时分享光标悬停项），生成随机 URL 并写入系统剪贴板
- **yazi 内原生悬浮面板（非挂起）**：通过官方 `Modal:children_add` 浮层叠加显示（位置在屏幕上方约 1/3 处），不新开窗口、不挂起 yazi 界面；固定宽高不随列表增减跳动，右侧带垂直滚动条，支持 `h`/`l` 横向滚动查看长路径；打开即自动聚焦面板按键，`q` 关闭后立即交还给 yazi
- **仿 yazi 交互**：`j` 下移、`k` 上移、`y` 复制链接、`d` 删除当前分享（只取消分享，**不会删除磁盘上的文件**）
- **保留原始文件名**：文件分享链接形如 `http://<IP>:<端口>/<token>/<原始文件名>`，响应头同时带 `Content-Disposition: ...; filename*=UTF-8''<编码后的原名>`。浏览器另存/下载（含 `?download=1` 强制附件下载）会还原中文、空格等原始文件名，且默认 `inline` 不影响在线预览（不支持子路径伪造文件名，改成别的文件名访问返回 404）
- **断点续传**：完整支持 HTTP `Range`（`bytes=start-end`、`bytes=start-`、`bytes=-suffix`），返回 `206 Partial Content` 和 `Content-Range`，支持 `HEAD` 与 `Accept-Ranges`；下载中断后可用 `curl -C -` 或 aria2 等工具续传
- **多线程下载**：服务端按连接分配线程并发处理分块请求，支持 aria2 等多连接下载器加速（如 `aria2c -x16 -s16 "<分享URL>"`），也支持多设备同时下载
- **安全边界**：
  - 每个分享对应 32 位十六进制随机 token（128 bit），URL 形如 `http://<IP>:<端口>/<token>`；修改 token 只会得到 404，且没有公开列表页可枚举分享
  - 文件分享只允许访问根 URL，带子路径一律 404
  - 目录分享先解码并拒绝 `..` 等路径穿越段，再对真实路径（`canonicalize`）做分享根目录前缀校验，**符号链接指向根目录之外会被 403 拒绝**
  - 所有文件请求只读，非 GET/HEAD/POST 一律 405
  - 管理接口 `/-/api/*` 同时校验**来源 IP 必须是回环地址**和 64 位十六进制 `X-Admin-Token` 头，局域网其他机器无法查看或篡改你的分享列表
- **自动失效与手动停止**：服务不随系统启动、不驻留开机项，关机或重启后共享自然失效；支持一键停止全部或面板内删除单个分享；正常退出时自动删除状态文件
- **低资源占用**：服务端空闲 CPU 约 0%，RSS 约 4 MB；二进制约 570 KB

## 依赖

- 运行：`curl`（仅插件 Lua 侧调用本机管理接口用）、`setsid`（util-linux，Linux 发行版自带）
- 跨平台或自行编译：Rust（1.80+，纯标准库实现，编译无需访问 crates.io）

## 安装

仓库已附带 Linux x86_64 预编译二进制 `assets/share-yazi`，安装后即可使用。由于 yazi 的 `ya pkg` 会把文件设为只读（`0444`）且只部署 `main.lua` 和 `assets/` 等内容，插件首次运行时会自动把 `assets/share-yazi` 复制到 `~/.local/share/share.yazi/share-yazi` 并加上执行权限（以后 `ya pkg upgrade` 更新预编译二进制也会自动同步到该目录，不影响升级）。

```bash
ya pkg add lhongyan/share
```

或手动克隆：

```bash
git clone https://github.com/lhongyan/share.yazi ~/.config/yazi/plugins/share.yazi
```

**其他平台 / 架构或想自行编译**：

```bash
cd ~/.config/yazi/plugins/share.yazi
cargo build --release
cp target/release/share-yazi ~/.local/share/share.yazi/share-yazi
chmod 755 ~/.local/share/share.yazi/share-yazi
```

开发调试时也可以把编译产物放到仓库目录的 `bin/share-yazi`（可执行），插件会优先使用它而不覆盖。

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
desc = "分享面板（j/k 移动，y 复制，d 删除，q 关闭）"

[[mgr.prepend_keymap]]
on   = [ ",", "x" ]
run  = "plugin share stop"
desc = "停止全部分享"
```

## 使用

| 操作 | 按键 |
| --- | --- |
| 分享选中（可多选）或悬停的文件/目录，URL 写入剪贴板 | `,s` |
| 打开悬浮分享面板（自动聚焦到面板） | `,l` |
| 停止全部分享（服务端退出） | `,x` |

弹出面板内按键（与 yazi 习惯一致）：

| 按键 | 作用 |
| --- | --- |
| `j` / `↓` | 向下移动 |
| `k` / `↑` | 向上移动 |
| `h` / `←` | 路径向左滚动（查看被截断的长路径左侧） |
| `l` / `→` | 路径向右滚动（查看长路径右侧），面板右侧带垂直滚动条 |
| `y` | 复制当前项的分享链接到剪贴板 |
| `d` | 删除当前分享（URL 立即失效，原文件不受影响） |
| `q` / `Esc` | 关闭弹出面板，交还键盘焦点给 yazi |

面板打开期间只响应上述候选键，其他按键会被面板截获忽略（既不会穿透触发 yazi 的移动/删除/任务管理等操作，也不会误关面板）。

## 使用建议

- 对方用浏览器直接打开分享链接即可预览或下载（自动保留原文件名）。命令行下载：英文文件名直接 `curl -O <URL>` 即存为原名；中文文件名建议 `curl -o "目标文件名" <URL>`，续传加 `-C -`
- 多线程加速：让对方用 `aria2c -x16 -s16 <URL>` 多线程下载。
- 目录分享打开后是一个带大小标注的网页列表，中文名和含空格文件名都能正常浏览下载；点击文件名旁的 `[下载]`（即加 `?download=1`）强制作为附件保存，直接点击文件名按 MIME 类型内联打开（适合在线预览图片/PDF/视频，视频支持拖动进度条）。
- 同一局域网内任何拿到 URL 的人都能下载对应文件，且 HTTP 为明文传输，请勿用于分享敏感资料；用完按 `,x` 立即关闭服务。

## 实现原理

- `main.lua`：取 `cx.active` 选中项（或悬停项），通过 `setsid -f bin/share-yazi serve` 启动服务端，轮询 `/-/api/ping`（最长约 2.5 秒）确认就绪后调用 `/-/api/add`，用 `ya.clipboard()` 写入系统剪贴板。
- 悬浮面板渲染：`Modal:children_add` 把自定义组件（带 `_id`）挂到 yazi 的 `Modal` 层，在 `redraw()` 中用 `ui.Clear`、`ui.Border`、`ui.Text` 绘制 Gruvbox Dark 配色弹窗，状态更新后调用 `ui.render()` 即时重绘。
- 悬浮面板按键：在主界面不挂起的前提下用 `ya.which({ cands = ..., silent = true })` 循环读键——yazi 原生把按键分发给 `Which` 层，面板自动获得键盘焦点，退出循环时通过 `Modal:children_remove` 移除浮层并恢复 yazi 按键分发。
- `src/main.rs`（`serve` 子命令）：绑定 `0.0.0.0` 随机端口，纯 `std` 解析 HTTP/1.1，为每个连接开线程流式发送文件（64 KB 缓冲，支持大文件与 Range），跳过 `getfqdn` 避免慢 DNS 下反查 IP 卡顿。状态保存在 `~/.local/state/share.yazi/state.json`（权限 `0600`），收到 `SIGINT`/`SIGTERM` 或 `/shutdown` 请求时退出并删除。
  - 二进制还保留了独立的 `panel` 子命令（纯 Rust TUI），可在独立终端里直接运行 `~/.local/share/share.yazi/share-yazi panel` 使用（注意面板快捷键以 `q/j/k/y/d` 的 yazi 内 Lua 悬浮面板为准）。

## License

MIT

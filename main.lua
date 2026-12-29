-- share.yazi：局域网分享选中的文件/文件夹
-- 用法：plugin share [add|panel|stop]（默认 add）

local function plugin_dir()
	if rt and rt.path and rt.path.config_dir then
		return tostring(rt.path.config_dir:join("plugins/share.yazi"))
	end
	local base = os.getenv("XDG_CONFIG_HOME") or (os.getenv("HOME") .. "/.config")
	return base .. "/yazi/plugins/share.yazi"
end

local DEV_BIN = plugin_dir() .. "/bin/share-yazi"
local ASSET_BIN = plugin_dir() .. "/assets/share-yazi"
local DATA_BIN_DIR = (os.getenv("XDG_DATA_HOME") or (os.getenv("HOME") .. "/.local/share")) .. "/share.yazi"
local LOCAL_BIN = DATA_BIN_DIR .. "/share-yazi"

local STATE_FILE = (os.getenv("XDG_STATE_HOME") or (os.getenv("HOME") .. "/.local/state"))
	.. "/share.yazi/state.json"

local function notify(msg, level, timeout)
	ya.notify({ title = "局域网分享", content = msg, level = level or "info", timeout = timeout or 4 })
end

local function run(cmd)
	local child = Command(cmd[1])
	for i = 2, #cmd do
		child:arg(cmd[i])
	end
	local out = child:stdout(Command.PIPED):stderr(Command.NULL):output()
	if out and out.status.success then
		return out.stdout
	end
end

-- 解析可执行的服务端二进制：
-- 1. 开发目录下自行编译的 bin/share-yazi 优先
-- 2. 否则把随 ya pkg 分发的 assets/share-yazi（只读无执行权限）复制到用户数据目录并赋予执行权限
local function ensure_binary()
	if run({ "sh", "-c", 'test -x "$1"', "sh", DEV_BIN }) ~= nil then
		return DEV_BIN
	end
	local ok = run({
		"sh", "-c",
		'set -e; d="$1"; a="$2"; mkdir -p "$d"; if [ ! -x "$d/share-yazi" ] || ! cmp -s "$a" "$d/share-yazi"; then t="$d/.share-yazi.new.$$"; cp "$a" "$t"; chmod 755 "$t"; mv -f "$t" "$d/share-yazi"; fi',
		"sh", DATA_BIN_DIR, ASSET_BIN,
	})
	if ok ~= nil then
		return LOCAL_BIN
	end
	return nil
end

local function read_state()
	local f = io.open(STATE_FILE, "r")
	if not f then
		return nil
	end
	local content = f:read("*a")
	f:close()
	if not content then
		return nil
	end
	local port = content:match('"port"%s*:%s*(%d+)')
	local token = content:match('"admin_token"%s*:%s*"(%x+)"')
	if port and token then
		return { port = port, token = token }
	end
end

local function api(port, token, method, path, form)
	local args = {
		"-s", "-o", "-", "-w", "\n%{http_code}",
		"--max-time", "3",
		"-X", method,
		"-H", "X-Admin-Token: " .. token,
	}
	if form then
		for k, v in pairs(form) do
			args[#args + 1] = "--data-urlencode"
			args[#args + 1] = k .. "=" .. v
		end
	end
	args[#args + 1] = "http://127.0.0.1:" .. port .. path
	local out = run({ "curl", table.unpack(args) })
	if not out then
		return nil
	end
	local body, code = out:match("^(.*)\n(%d%d%d)$")
	if code == "200" then
		return body
	end
end

local function server_alive(st)
	return st and api(st.port, st.token, "GET", "/-/api/ping") == "ok"
end

local function ensure_server(bin)
	local st = read_state()
	if server_alive(st) then
		return st
	end
	Command("setsid")
		:arg({ "-f", bin, "serve" })
		:stdin(Command.NULL):stdout(Command.NULL):stderr(Command.NULL)
		:spawn()
	for _ = 1, 25 do
		ya.sleep(0.1)
		st = read_state()
		if server_alive(st) then
			return st
		end
	end
end

local function set_clipboard(text)
	local ok = pcall(ya.clipboard, text)
	if ok then
		return
	end
	local pipe
	if os.getenv("XDG_SESSION_TYPE") == "wayland" then
		pipe = "wl-copy"
	else
		pipe = "xclip -selection clipboard"
	end
	local child = Command("sh")
		:arg({ "-c", 'printf %s "$SHARE_CB" | ' .. pipe })
		:env("SHARE_CB", text)
		:stdin(Command.NULL):stdout(Command.NULL):stderr(Command.NULL)
		:spawn()
	if child then
		child:wait()
	end
end

-- ya.sync 的函数体会被序列化后在主线程重编译执行，不能捕获任何局部变量
local get_selected_paths = ya.sync(function()
	local tab, paths = cx.active, {}
	for _, f in pairs(tab.selected) do
		-- tab.selected 的值是 File 对象，需取其 .url 字段转为路径字符串
		local u = type(f) == "string" and f or tostring(f.url or f)
		paths[#paths + 1] = u
	end
	if #paths == 0 and tab.current.hovered then
		paths[1] = tostring(tab.current.hovered.url)
	end
	return paths
end)

local function cmd_add()
	local paths = get_selected_paths()
	if #paths == 0 then
		return notify("没有选中的文件", "warn")
	end
	local bin = ensure_binary()
	if not bin then
		return notify("未找到服务端二进制（缺少 assets/share-yazi 或无写权限）", "error")
	end
	local st = ensure_server(bin)
	if not st then
		return notify("服务端启动失败（需要 curl）", "error")
	end
	local urls, failed = {}, {}
	for _, p in ipairs(paths) do
		local res = api(st.port, st.token, "POST", "/-/api/add", { path = p })
		local url = res and res:match("^%x+\t(.-)\n?$")
		if url and url ~= "" then
			urls[#urls + 1] = url
		else
			failed[#failed + 1] = p
		end
	end
	if #urls == 0 then
		return notify("添加分享失败：路径不存在或无法访问\n" .. table.concat(failed, "\n"), "error")
	end
	local text = table.concat(urls, "\n")
	set_clipboard(text)
	local msg
	if #urls > 1 then
		msg = "已复制 " .. #urls .. " 个分享链接到剪贴板"
	else
		msg = "分享链接已复制到剪贴板\n" .. text
	end
	if #failed > 0 then
		msg = msg .. "\n（" .. #failed .. " 项失败）"
	end
	notify(msg)
end

-- 非挂起式悬浮面板：通过 Modal:children_add 把自绘组件叠加在 yazi 界面上，
-- 用 ya.which({silent = true}) 原生捕获按键（yazi 不挂起，按键也不会触发文件操作）。

local PANEL_CANDS = {
	{ on = { "j", "<Down>" }, desc = "下一项" },
	{ on = { "k", "<Up>" }, desc = "上一项" },
	{ on = { "h", "<Left>" }, desc = "向左滚动" },
	{ on = { "l", "<Right>" }, desc = "向右滚动" },
	{ on = "y", desc = "复制链接" },
	{ on = "d", desc = "删除分享" },
	{ on = { "q", "<Esc>" }, desc = "关闭面板" },
}

local fetch_rows = nil

local panel_update = ya.sync(function(st, patch)
	st._share_panel = st._share_panel or {}
	for k, v in pairs(patch) do
		st._share_panel[k] = v
	end
	ui.render()
end)

local panel_get_list_h = ya.sync(function(st)
	local p = st._share_panel
	return (p and p.list_h) or 15
end)

local panel_is_open = ya.sync(function(st)
	return st._share_panel ~= nil and st._share_panel.open == true
end)

local panel_mount = ya.sync(function(st)
	local prev = st._share_panel or {}
	st._share_panel = {
		rows = prev.rows or {}, selected = prev.selected or 1,
		scroll = prev.scroll or 1, h_off = prev.h_off or 0,
		list_h = prev.list_h or 15, open = prev.open ~= false,
	}
	local Panel = { _id = "share.yazi.panel" }
	Panel.__index = Panel

	function Panel:new(area)
		return setmetatable({ _area = area }, self)
	end

	local function pad_line(str, width)
		local w = #str
		if ui.width then
			local ok, res = pcall(ui.width, str)
			if ok and tonumber(res) then w = tonumber(res) end
		end
		if w < width then
			return str .. string.rep(" ", width - w)
		end
		return str
	end

	-- 按 UTF-8 字符数截取子串（start 为 1 起始的字符序号）
	local function utf8_sub(str, start)
		if start <= 1 then return str end
		local i, n, len = 1, 1, #str
		while i <= len and n < start do
			local b = str:byte(i)
			if b < 0x80 then i = i + 1
			elseif b < 0xE0 then i = i + 2
			elseif b < 0xF0 then i = i + 3
			else i = i + 4 end
			n = n + 1
		end
		return str:sub(i)
	end

	function Panel:redraw()
		local p = st._share_panel
		if not p or not p.open then
			return {}
		end
		local area = self._area
		local rows = p.rows or {}
		local total = #rows

		-- 固定宽高：只随屏幕尺寸变化，不随列表内容或选中项变化
		local bw = math.floor(area.w * 0.6)
		if bw < 30 then bw = math.min(area.w - 4, 30) end
		if bw > area.w - 4 then bw = area.w - 4 end
		if bw < 12 then bw = area.w end

		local bh = math.floor(area.h * 0.5)
		if bh < 8 then bh = math.min(area.h - 2, 8) end
		if bh > area.h - 2 then bh = area.h - 2 end
		if bh < 4 then bh = math.max(2, area.h - 2) end

		local list_h = math.max(1, bh - 3)
		p.list_h = list_h

		local bx = area.x + math.max(0, math.floor((area.w - bw) / 2))
		local by = area.y + math.max(0, math.floor(area.h / 3))
		if by + bh > area.y + area.h - 1 then
			by = area.y + math.max(0, area.h - bh - 1)
		end

		local box = ui.Rect { x = bx, y = by, w = bw, h = bh }
		local border_style = th.mgr.border_style or ui.Style()
		local sel_style = (th.indicator and th.indicator.current) or ui.Style():reverse(true)
		local title_style = ui.Style():bold()
		local base_style = ui.Style()
		local track_style = border_style

		local out = {
			ui.Clear(box),
			ui.Border(ui.Edge.ALL):area(box):type(ui.Border.ROUNDED):style(border_style),
		}

		local tx, tw = bx + 1, bw - 4
		local bar_x = bx + bw - 2
		out[#out + 1] = ui.Text(pad_line(" 分享 (" .. total .. ")", tw + 2))
			:area(ui.Rect { x = tx, y = by + 1, w = tw + 2, h = 1 })
			:style(title_style)

		local scroll = math.max(1, p.scroll or 1)
		local h_off = p.h_off or 0

		-- 固定高度的列表行（空位也补齐背景，保证框高恒定）
		for r = 1, list_h do
			local i = scroll + r - 1
			local y = by + 1 + r
			local text = ""
			local style = base_style
			if i <= total then
				local item = rows[i]
				local sel = (i == p.selected)
				text = (sel and " ▸ " or "   ") .. utf8_sub(item.path, h_off + 1)
				style = sel and sel_style or base_style
			end
			out[#out + 1] = ui.Text(pad_line(text, tw))
				:area(ui.Rect { x = tx, y = y, w = tw, h = 1 }):style(style)

			-- 右侧垂直滚动条：轨道 + 滑块
			local bar_char, bar_style = "│", track_style
			if total > list_h then
				local thumb_h = math.max(1, math.floor(list_h * list_h / total))
				local max_scroll = total - list_h
				local cur_off = math.min(max_scroll, math.max(0, scroll - 1))
				local thumb_pos = math.floor(cur_off * (list_h - thumb_h) / max_scroll + 0.5) + 1
				if r >= thumb_pos and r < thumb_pos + thumb_h then
					bar_char, bar_style = "█", title_style
				end
			end
			out[#out + 1] = ui.Text(bar_char)
				:area(ui.Rect { x = bar_x, y = y, w = 1, h = 1 }):style(bar_style)
		end

		return out
	end

	if not st._share_modal_id then
		st._share_modal_id = Modal:children_add(Panel, 2000)
	end
	ui.render()
end)

local panel_unmount = ya.sync(function(st)
	st._share_panel = nil
	if st._share_modal_id then
		Modal:children_remove(st._share_modal_id)
		st._share_modal_id = nil
	end
	ui.render()
end)

fetch_rows = function(st)
	local body = api(st.port, st.token, "GET", "/-/api/list")
	local rows = {}
	for line in (body or ""):gmatch("[^\r\n]+") do
		local token, url, kind, path = line:match("^(%x+)\t([^\t]+)\t([^\t]+)\t(.*)$")
		if token then
			rows[#rows + 1] = { token = token, url = url, kind = kind, path = path }
		end
	end
	table.sort(rows, function(a, b) return a.path < b.path end)
	return rows
end

local function clamp_index(i, n)
	if n <= 0 then return 1 end
	if i < 1 then return 1 end
	if i > n then return n end
	return i
end

local function utf8_len(str)
	local cont = select(2, str:gsub("[\128-\191]", ""))
	return #str - cont
end

-- 保证选中项落在以 scroll 为起点的可视窗口内
local function fix_scroll(selected, scroll, list_h, total)
	scroll = math.max(1, math.min(scroll, math.max(1, total - list_h + 1)))
	if selected < scroll then
		scroll = selected
	elseif selected >= scroll + list_h then
		scroll = selected - list_h + 1
	end
	return math.max(1, math.min(scroll, math.max(1, total - list_h + 1)))
end

local function max_h_offset(rows, total)
	local longest = 0
	for i = 1, total do
		local n = utf8_len(rows[i].path)
		if n > longest then longest = n end
	end
	return math.max(0, longest - 20)
end

local function cmd_panel()
	local bin = ensure_binary()
	if not bin then
		return notify("未找到服务端二进制（缺少 assets/share-yazi）", "error")
	end
	local st = ensure_server(bin)
	if not st then
		return notify("服务端启动失败", "error")
	end
	if panel_is_open() then
		return notify("分享面板已打开", "warn")
	end

	local rows = fetch_rows(st)
	local selected = 1
	local scroll = 1
	local h_off = 0
	local list_h = panel_get_list_h()
	panel_mount()
	panel_update({ rows = rows, selected = selected, scroll = scroll, h_off = h_off, open = true })

	local ok, err = pcall(function()
		while true do
			local idx = ya.which({ cands = PANEL_CANDS, silent = true })
			if idx == nil then
				-- 非候选键忽略
			elseif idx == 7 then
				break -- q / Esc
			elseif idx == 1 then
				list_h = panel_get_list_h()
				selected = clamp_index(selected + 1, #rows)
				scroll = fix_scroll(selected, scroll, list_h, #rows)
				panel_update({ selected = selected, scroll = scroll })
			elseif idx == 2 then
				list_h = panel_get_list_h()
				selected = clamp_index(selected - 1, #rows)
				scroll = fix_scroll(selected, scroll, list_h, #rows)
				panel_update({ selected = selected, scroll = scroll })
			elseif idx == 3 then
				h_off = math.max(0, h_off - 10)
				panel_update({ h_off = h_off })
			elseif idx == 4 then
				h_off = math.min(max_h_offset(rows, #rows), h_off + 10)
				panel_update({ h_off = h_off })
			elseif idx == 5 then
				if rows[selected] then
					set_clipboard(rows[selected].url)
					notify("已复制链接", "info", 2)
				else
					notify("当前没有可复制的分享", "warn", 2)
				end
			elseif idx == 6 then
				list_h = panel_get_list_h()
				if rows[selected] then
					local tok = rows[selected].token
					api(st.port, st.token, "POST", "/-/api/remove", { token = tok })
					rows = fetch_rows(st)
					selected = clamp_index(selected, #rows)
					scroll = fix_scroll(selected, scroll, list_h, #rows)
					panel_update({ rows = rows, selected = selected, scroll = scroll })
					notify("已取消该分享，链接已失效", "info", 2)
				else
					notify("当前没有可删除的分享", "warn", 2)
				end
			end
		end
	end)

	panel_unmount()
	if not ok then
		notify("面板异常退出: " .. tostring(err), "error")
	end
end

local function cmd_stop()
	local st = read_state()
	if server_alive(st) then
		api(st.port, st.token, "POST", "/-/api/shutdown")
		os.remove(STATE_FILE)
		notify("已停止全部分享")
	else
		os.remove(STATE_FILE)
		notify("没有正在运行的分享服务", "warn")
	end
end

return {
	entry = function(_, job)
		local ok, err = pcall(function()
			local action = (job.args and job.args[1]) or "add"
			if action == "add" then
				cmd_add()
			elseif action == "panel" then
				cmd_panel()
			elseif action == "stop" then
				cmd_stop()
			else
				notify("未知命令: " .. tostring(action), "error")
			end
		end)
		if not ok then
			ya.err("share.yazi error: " .. tostring(err))
			ya.notify({ title = "share.yazi 错误", content = tostring(err), level = "error", timeout = 15 })
		end
	end,
}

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

local function notify(msg, level)
	ya.notify({ title = "局域网分享", content = msg, level = level or "info", timeout = 4 })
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
	local msg = (#urls > 1 and (#urls .. " 个分享链接已复制到剪贴板\n") or "分享链接已复制到剪贴板\n") .. text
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
	{ on = "y", desc = "复制链接" },
	{ on = "d", desc = "删除分享" },
	{ on = { "q", "<Esc>" }, desc = "关闭面板" },
}

local fetch_rows = nil

local panel_set_state = ya.sync(function(st, rows, selected, msg, open)
	st._share_panel = st._share_panel or {}
	local p = st._share_panel
	if rows ~= nil then p.rows = rows end
	if selected ~= nil then p.selected = selected end
	if msg ~= nil then p.msg = msg end
	if open ~= nil then p.open = open end
	ui.render()
end)

local panel_is_open = ya.sync(function(st)
	return st._share_panel ~= nil and st._share_panel.open == true
end)

local panel_mount = ya.sync(function(st)
	st._share_panel = st._share_panel or { rows = {}, selected = 1, msg = "", open = true }
	local Panel = { _id = "share.yazi.panel" }
	Panel.__index = Panel

	function Panel:new(area)
		return setmetatable({ _area = area }, self)
	end

	local function pad_line(s, width)
		local w = #s
		if ui.width then
			local ok, res = pcall(ui.width, s)
			if ok and tonumber(res) then w = tonumber(res) end
		end
		if w < width then
			return s .. string.rep(" ", width - w)
		end
		return s
	end

	function Panel:redraw()
		local p = st._share_panel
		if not p or not p.open then
			return {}
		end
		local area = self._area
		local rows = p.rows or {}
		local total = #rows
		local max_show = math.max(1, area.h - 10)
		local shown = (total == 0 and 1 or math.min(total, max_show))

		-- 宽度自适应最长路径，但限制在舒适范围内
		local longest = 18
		for i = 1, math.min(total, max_show) do
			local len = #(" ▸ " .. rows[i].path)
			if ui.width then
				local ok, w = pcall(ui.width, " ▸ " .. rows[i].path)
				if ok and tonumber(w) then len = tonumber(w) end
			end
			if len > longest then longest = len end
		end
		local bw = math.min(area.w - 4, math.min(90, longest + 8))
		if bw < math.min(area.w - 4, 28) then bw = math.min(area.w - 4, 28) end
		if bw < 12 then bw = area.w end

		local msg = p.msg or ""
		local has_msg = (msg ~= "" and msg ~= "就绪")
		local bh = 2 + 1 + shown + (has_msg and 1 or 0)
		if bh > area.h - 2 then bh = area.h - 2 end
		local bx = area.x + math.max(0, math.floor((area.w - bw) / 2))
		local by = area.y + math.max(0, math.floor((area.h - bh) / 2))
		local box = ui.Rect { x = bx, y = by, w = bw, h = bh }

		-- 全部颜色跟随 yazi 当前主题（th）
		local border_style = th.mgr.border_style or ui.Style()
		local sel_style = th.indicator and th.indicator.current or ui.Style():reverse(true)
		local title_style = ui.Style():bold()
		local base_style = ui.Style()
		local hint_style = th.mgr.border_style or ui.Style()

		local out = {
			ui.Clear(box),
			ui.Border(ui.Edge.ALL):area(box):type(ui.Border.ROUNDED):style(border_style),
		}
		local tx, tw = bx + 2, bw - 4
		out[#out + 1] = ui.Text(pad_line(" 分享 (" .. total .. ")", tw))
			:area(ui.Rect { x = tx, y = by + 1, w = tw, h = 1 })
			:style(title_style)

		if total == 0 then
			out[#out + 1] = ui.Text(pad_line("   （暂无分享）", tw))
				:area(ui.Rect { x = tx, y = by + 2, w = tw, h = 1 })
				:style(base_style)
		else
			local first = 1
			if total > max_show then
				first = p.selected - max_show + 1
				if first < 1 then first = 1 end
				if first + max_show - 1 > total then first = total - max_show + 1 end
				if first < 1 then first = 1 end
			end
			for i = first, math.min(total, first + shown - 1) do
				local r = rows[i]
				local sel = (i == p.selected)
				local line = (sel and " ▸ " or "   ") .. r.path
				out[#out + 1] = ui.Text(pad_line(line, tw))
					:area(ui.Rect { x = tx, y = by + 2 + (i - first), w = tw, h = 1 })
					:style(sel and sel_style or base_style)
			end
		end

		if has_msg then
			out[#out + 1] = ui.Text(pad_line(" " .. msg, tw))
				:area(ui.Rect { x = tx, y = by + 2 + shown, w = tw, h = 1 })
				:style(hint_style)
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
	panel_set_state(rows, selected, "", true)
	panel_mount()

	local ok, err = pcall(function()
		while true do
			local idx = ya.which({ cands = PANEL_CANDS, silent = true })
			if idx == nil then
				-- 非候选键忽略，不关闭面板也不传递给 yazi
			elseif idx == 5 then
				break -- q / Esc
			elseif idx == 1 then
				selected = clamp_index(selected + 1, #rows)
				panel_set_state(nil, selected, "", nil)
			elseif idx == 2 then
				selected = clamp_index(selected - 1, #rows)
				panel_set_state(nil, selected, "", nil)
			elseif idx == 3 then
				if rows[selected] then
					local url = rows[selected].url
					set_clipboard(url)
					panel_set_state(nil, nil, "已复制链接", nil)
				else
					panel_set_state(nil, nil, "没有可复制的分享", nil)
				end
			elseif idx == 4 then
				if rows[selected] then
					local tok = rows[selected].token
					api(st.port, st.token, "POST", "/-/api/remove", { token = tok })
					rows = fetch_rows(st)
					selected = clamp_index(selected, #rows)
					panel_set_state(rows, selected, "已取消该分享（链接已失效）", nil)
				else
					panel_set_state(nil, nil, "当前没有可取消的分享", nil)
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

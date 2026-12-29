-- share.yazi：局域网分享选中的文件/文件夹
-- 用法：plugin share [add|panel|stop]（默认 add）

local function plugin_dir()
	if rt and rt.path and rt.path.config_dir then
		return tostring(rt.path.config_dir:join("plugins/share.yazi"))
	end
	local base = os.getenv("XDG_CONFIG_HOME") or (os.getenv("HOME") .. "/.config")
	return base .. "/yazi/plugins/share.yazi"
end

local BIN = plugin_dir() .. "/bin/share-yazi"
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

local function ensure_server()
	local st = read_state()
	if server_alive(st) then
		return st
	end
	Command("setsid")
		:arg({ "-f", BIN, "serve" })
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
	for _, u in pairs(tab.selected) do
		paths[#paths + 1] = tostring(u)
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
	local st = ensure_server()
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

local function cmd_panel()
	local st = ensure_server()
	if not st then
		return notify("服务端启动失败", "error")
	end
	-- 官方 fzf/zoxide 同款：挂起 yazi 界面，把 tty 交给面板，退出后恢复
	local permit = ui.hide()
	local ok, err = pcall(function()
		local child = Command(BIN):arg("panel")
			:stdin(Command.INHERIT):stdout(Command.INHERIT):stderr(Command.INHERIT):spawn()
		if not child then
			error("无法启动面板进程")
		end
		local ret, werr = child:wait_with_output()
		if not ret then
			error("wait_with_output 失败: " .. tostring(werr))
		end
	end)
	permit:drop()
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
	end,
}

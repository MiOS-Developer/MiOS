-- AI-hint: Loads a Hyprland Lua file under a stand-in hl that accepts anything, and prints every key it binds: key, uninhibited, in every submap, on release, command. Then binds the key given as second argument once more, as the file itself would, and prints what became of its flags.
-- AI-related: src/mios-rs/mios-tests/src/dock_and_shell_qml/design.rs, usr/share/mios/hyprland/hyprland.lua
local any = {}
setmetatable(any, { __index = function() return any end, __call = function() return any end })
local binds, order = {}, {}
local function id(key) return (key:gsub('%s', ''):lower()) end
hl = setmetatable({
  dsp = setmetatable({ exec_cmd = function(command) return { command = command } end }, getmetatable(any)),
  bind = function(key, action, flags)
    if not binds[id(key)] then order[#order + 1] = id(key) end
    binds[id(key)] = { action = action, flags = flags or {} }
    return any
  end,
  get_monitors = function() return {} end,
  get_active_window = function() end,
}, getmetatable(any))
io.popen, os.execute = nil, nil
-- The file's own hl.bind is local to it, so the last bind is made from inside the file.
local file = assert(io.open(arg[1]))
local source = file:read('*a') .. '\nMIOS_TEST_BIND = hl.bind\n'
file:close()
assert(load(source, arg[1]))()
for _, key in ipairs(order) do
  local b = binds[key]
  print(table.concat({ key, tostring(b.flags.dont_inhibit == true), tostring(b.flags.submap_universal == true),
    tostring(b.flags.release == true), tostring(type(b.action) == 'table' and b.action.command) }, '\t'))
end
local given, left = { release = true }, {}
MIOS_TEST_BIND(arg[2], {}, given)
for name, value in pairs(given) do left[#left + 1] = name .. '=' .. tostring(value) end
print('again', tostring(binds[id(arg[2])].flags.release == true), table.concat(left, ' '))

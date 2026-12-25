-- Exercise exact generator-owned helper text with a mock compositor.
local root=arg[1] or "."
local f=assert(io.open(root.."/tools/native/mios-gen/src/render.rs","r"))
local source=f:read("*a"); f:close()
local helper=assert(source:match('const MONITOR_PROFILE_HELPERS: &str = r#"(.-)"#;'))
local prefix=[[
local mios_monitor_base={output="",mode="preferred",scale=1,cm="srgb",bitdepth=8,vrr=0}
local mios_monitor_profiles={
 HDMI={output="HDMI",mode="2560x1440@144",scale=1,cm="hdr",bitdepth=10,sdrbrightness=2,sdrsaturation=1,sdr_min_luminance=0.2,sdr_max_luminance=200,vrr=0},
 DP={output="DP",mode="preferred",scale=1,cm="srgb",bitdepth=8,vrr=1}
}
]]
local last, fail, n
hl={monitor=function(spec)
 if fail then error("mock compositor refused rule") end
 last=spec; n=(n or 0)+1
end}
assert(load(prefix..helper))()
MIOS_APPLY_MONITOR_GEOMETRY{output="HDMI",scale=1.25}
assert(last.cm=="hdr" and last.bitdepth==10 and last.sdrbrightness==2 and last.sdr_max_luminance==200 and last.vrr==0)
assert(last.scale==1.25 and last.mode=="2560x1440@144")
MIOS_APPLY_MONITOR_GEOMETRY{output="HDMI",mode="2560x1440@60"}
assert(last.cm=="hdr" and last.sdrbrightness==2 and last.scale==1.25)
MIOS_APPLY_MONITOR_GEOMETRY{output="DP",scale=1.5}
assert(last.cm=="srgb" and last.bitdepth==8 and last.vrr==1)
MIOS_APPLY_MONITOR_GEOMETRY{output="OTHER",scale=1.25}
assert(last.cm=="srgb" and last.bitdepth==8 and last.vrr==0)
assert(not pcall(MIOS_APPLY_MONITOR_GEOMETRY,{output="HDMI",cm="srgb"}))
MIOS_APPLY_MONITOR_RULE{output="HDMI",sdrbrightness=1.75}
MIOS_APPLY_MONITOR_GEOMETRY{output="HDMI",transform=1}
assert(last.sdrbrightness==1.75 and last.cm=="hdr")
fail=true; assert(not pcall(MIOS_APPLY_MONITOR_RULE,{output="HDMI",sdrbrightness=1}))
fail=false; MIOS_APPLY_MONITOR_GEOMETRY{output="HDMI",mode="2560x1440@120"}
assert(last.sdrbrightness==1.75 and last.cm=="hdr")
MIOS_APPLY_MONITOR_RULE{output="HDMI",disabled=true}
assert(last.disabled==true and last.cm=="hdr")
MIOS_APPLY_MONITOR_RULE{output="HDMI",disabled=false}
assert(last.disabled==false and last.cm=="hdr")
print("monitor profile geometry: 10 mocked transitions passed")

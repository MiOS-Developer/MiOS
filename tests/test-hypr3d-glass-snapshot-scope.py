#!/usr/bin/env python3
# AI-hint: Gate for the Hypr3D room glass fix: hyprglass must leave its pane, edge pass and shaped glass out of a window snapshot Hypr3D takes (a scope Hypr3D opens around every capture), and keep them in Hyprland's own snapshots.
# AI-related: usr/share/mios/hyprland/patches/hypr3d-mios-glass-snapshot-scope.patch, usr/share/mios/hyprland/patches/hyprglass-mios-glass.patch, usr/share/mios/mios.toml
# AI-functions: added, hunk, ScopeExport, ScopeUse, Ssot
"""Static gate. The live proof is the room on a MiOS desktop: a translucent terminal shows the frosted room
behind it instead of a dark slab (b550, 2026-12-12: before the fix a forced red tint reached only the edge).
Both patches were also applied to their pinned upstream revisions (hyprglass 56714382, Hypr3D 1e9559cc)."""
import pathlib
import re
import tomllib
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]
H3D = "usr/share/mios/hyprland/patches/hypr3d-mios-glass-snapshot-scope.patch"
HG = "usr/share/mios/hyprland/patches/hyprglass-mios-glass.patch"
SYMBOL = "mios_hyprglass_snapshot_scope_v1"


def added(patch, path):
    """The lines a patch adds to one file (new file or hunk), without the leading '+'."""
    text = (ROOT / patch).read_text()
    parts = text.split("diff --git a/" + path + " b/" + path + "\n", 1)
    if len(parts) < 2:
        return ""
    section = parts[1].split("\ndiff --git ", 1)[0]
    return "\n".join(l[1:] for l in section.splitlines() if l.startswith("+") and not l.startswith("+++"))


def hunk(patch, path):
    text = (ROOT / patch).read_text()
    parts = text.split("diff --git a/" + path + " b/" + path + "\n", 1)
    return parts[1].split("\ndiff --git ", 1)[0] if len(parts) == 2 else ""


class ScopeExport(unittest.TestCase):
    """hyprglass: the export and every glass path it gates."""

    def test_export_counts_scopes(self):
        src = added(HG, "src/MiosGlass.cpp")
        m = re.search(r'extern "C" __attribute__\(\(visibility\("default"\)\)\) void ' + SYMBOL + r"\(int enter\) \{(.*?)\n\}", src, re.S)
        self.assertIsNotNone(m, "the scope is a default-visibility C export")
        body = m.group(1)
        self.assertIn("++RenderGuards::g_miosPluginSnapshotDepth", body)
        self.assertIn("g_miosPluginSnapshotDepth > 0", body, "a stray exit never drives the depth negative")
        self.assertIn(SYMBOL, added(HG, "src/MiosGlass.hpp"))

    def test_guard_needs_both_a_snapshot_pass_and_an_open_scope(self):
        guards = hunk(HG, "src/RenderGuards.hpp")
        self.assertRegex(guards, r"\+\s*return ctx\.m_renderingSnapshot && g_miosPluginSnapshotDepth > 0;",
                         "Hyprland's own snapshots (no scope open) keep their glass")

    def test_every_glass_path_is_gated(self):
        deco = hunk(HG, "src/GlassDecoration.cpp")
        # the pane is neither queued nor drawn
        self.assertRegex(deco, r"\+\s*if \(RenderGuards::isForeignRender\(ctx\) \|\| RenderGuards::isPluginSnapshot\(ctx\)\)\n\+?\s*return;")
        self.assertRegex(deco, r"\+\s*if \(ctx\.m_renderingCapture \|\| RenderGuards::isPluginSnapshot\(ctx\) \|\| \(!cachedOnly")
        mios = added(HG, "src/MiosGlass.cpp")
        edge = re.search(r"void CGlassEdgeDecoration::draw\(.*?\{\n(.*?)\n\s*return;", mios, re.S)
        self.assertIsNotNone(edge)
        self.assertIn("RenderGuards::isPluginSnapshot(ctx)", edge.group(1), "edge pass")
        shape = re.search(r"int mios_hyprglass_draw_shape_v1\(.*?if \(!ctx\.active\(\)(.*?)\)\n", mios, re.S)
        self.assertIsNotNone(shape)
        self.assertIn("RenderGuards::isPluginSnapshot(ctx)", shape.group(1), "shaped glass (hyprbars tab)")


class ScopeUse(unittest.TestCase):
    """Hypr3D: the scope wraps every window capture."""

    def test_capture_scope_opens_and_closes_it(self):
        h = hunk(H3D, "src/HyprlandCompat/WindowCapture.cpp")
        self.assertIn(f'dlsym(handle, "{SYMBOL}")', h)
        self.assertIn("RTLD_NOLOAD", h, "never loads hyprglass itself")
        ctor = re.search(r"explicit CForeignSnapshotScope\(.*?\n\s*: m_window\(window\) \{\n\+\s*hyprglassSnapshotScope\(1\);", h, re.S)
        self.assertIsNotNone(ctor, "the constructor opens the scope")
        self.assertRegex(h, r"~CForeignSnapshotScope\(\) \{\n\+\s*hyprglassSnapshotScope\(0\);", "the destructor closes it")

    def test_native_shaderglass_has_one_owner_and_one_material_pass(self):
        source = added(H3D, "src/main.cpp")
        renderer = added(H3D, "src/Render/GLScene.cpp")
        self.assertIn("Compat::findWindowById(entity.id)", source)
        self.assertIn("render.nativeGlass = !paneAttached && nativeRoomCrt(nativeOwner)", source)
        self.assertIn("render.crtEnabled = !render.nativeGlass && !paneAttached", source)
        self.assertIn("slab.front.nativeGlass = window.nativeGlass", renderer)
        self.assertIn("front.nativeGlass = back.nativeGlass = poly.nativeGlass", renderer)
        self.assertIn("ordered[j].nativeGlass == ordered[i].nativeGlass", renderer)
        self.assertIn("glUniform1i(m_nativeGlass, ordered[i].nativeGlass ? 1 : 0)", renderer)
        self.assertIn("uNativeGlass && !tex_outside", renderer)
        self.assertIn("C.rgb = corrected * C.a", renderer)
        self.assertIn("/usr/share/mios/shaderglass/crt/crt-geom.frag", renderer)
        self.assertRegex(renderer, r"if \(!sceneFS\)\s+sceneFS = compileShader\(GL_FRAGMENT_SHADER, sceneFragmentShader\)")

    def test_native_crt_maps_the_client_local_capture_and_curves_its_alpha(self):
        renderer = added(H3D, "src/Render/GLScene.cpp")
        asset = (ROOT / "usr/share/mios/shaderglass/crt/crt-geom.frag").read_text()
        self.assertIn("miosCRTGeom(sample_coord, miosRoomSourceSize())", renderer)
        self.assertIn("crtGeom_transform(crtGeom_vTexCoord)", renderer)
        self.assertIn("crtCoverage = crtGeom_corner(edge_coord)", renderer)
        self.assertIn("content.a = miosCRTNearest(edge_coord).a", renderer)
        self.assertIn("coverage=min(coverage,crtCoverage)", renderer)
        self.assertIn('native.find("uniform vec4 uGlassMetrics;")', renderer)
        # Scope the atlas-specific mapping and unpremultiplication to room
        # materials; the canvas and compositor-window shaders retain full UVs.
        self.assertRegex(asset, r"#ifdef MIOS_NATIVE_GLASS\s+vec2 miosRoomSourceSize\(")
        self.assertIn("round(abs(uGlassUV.zw * uGlassSurface.zw) * vec2(textureSize(tex, 0)))", asset)
        self.assertIn("uGlassUV.xy + vec2(uGlassSurface.x, 1.0 - uGlassSurface.y) * uGlassUV.zw", asset)
        self.assertIn("uGlassSurface.zw * vec2(uGlassUV.z, -uGlassUV.w)", asset)
        self.assertIn("0.5 / miosRoomSourceSize()", asset)
        self.assertIn("lo + span * clamp(uv, inset, vec2(1.0) - inset)", asset)
        self.assertRegex(asset, r"#ifdef MIOS_NATIVE_GLASS\s+c.rgb = clamp\(c.rgb / max\(c.a, 0.0001\), 0.0, miosCRTLimit\(\)\);\s+#endif")
        self.assertRegex(asset, r"#ifdef MIOS_NATIVE_GLASS\s+vec2 source = miosRoomSourceSize\(\);\s+#else")
        self.assertIn("miosViewport = max(vec2(1.0), round(miosViewport))", asset)
        self.assertIn("vec2 source = miosViewport;", asset)
        # The flat adapter passes the same cropped raster for exact and fallback
        # presets. Projected derivatives, not a fixed output size, filter the grid.
        flat = (ROOT / "usr/share/mios/hyprland/patches/hyprland-shaderglass.patch").read_text()
        self.assertIn("round(abs(miosFlatCrop.zw) * vec2(textureSize(tex, 0)))", flat)
        self.assertIn("miosCRTGeom(uv, raster)", flat)
        self.assertIn("uv = curved;", flat)
        self.assertIn("vec2 pixel = uv * raster;", flat)
        self.assertIn("abs(dFdx(pixel)) + abs(dFdy(pixel))", flat)

    def test_crt_contour_is_shared_by_the_pane_walls_material_and_halo(self):
        renderer = added(H3D, "src/Render/GLScene.cpp")
        contour = added(H3D, "src/Render/CRTContour.hpp")
        native_test = added(H3D, "tests/mios-bsp-regression.cpp")
        asset = (ROOT / "usr/share/mios/shaderglass/crt/crt-geom.frag").read_text()
        self.assertIn("slab.back.nativeGlass = slab.front.nativeGlass", renderer)
        self.assertIn("m_nativeContour.load(body)", renderer)
        self.assertIn("m_nativeContour.clip(q)", renderer)
        self.assertIn("m_nativeContour.inverse(q)", renderer)
        self.assertIn("CRTContour::legacyInverse(q,M[0]/std::max(M[1],1.f),appearance.selected?appearance.radius:m_rq.crtRadius)", renderer)
        self.assertIn("hgMaterial(edge_coord)", renderer)
        self.assertIn("miosCRTCoverageSDF(uv)", renderer)
        self.assertIn("miosCRTGeometry(coord)", renderer)
        self.assertIn("glUniform1i(m_nativeGlass, feedback.nativeGlass ? 1 : 0)", renderer)
        self.assertIn("screenToSource(p)-target", contour)
        self.assertIn("miosCRTGeometry(miosInputUV)", asset)
        self.assertIn("crtContourRegression()", native_test)
        self.assertIn("dot(err,err)<1e-10", native_test)

    def test_explicit_room_cycle_transfers_only_the_selected_mounted_owner(self):
        main = (ROOT / H3D).read_text().split("diff --git a/src/main.cpp b/src/main.cpp", 1)[1].split("\ndiff --git ", 1)[0]
        source = added(H3D, "src/main.cpp")
        renderer = added(H3D, "src/Render/GLScene.cpp")
        self.assertIn("targetCrtWindow(false)", source)
        self.assertIn("!owner->mapped()", source)
        self.assertIn("::Render::MiosShaderGlass::erase(owner)", source)
        self.assertIn("g_roomCrtPresets[id]={PHLWINDOWREF(owner),next}", source)
        self.assertIn("it->second.first.lock()!=owner", source)
        self.assertNotIn('invokeHyprctlCommand("keyword", "decoration:screen_shader', source)
        self.assertIn('screen_shader [[EMPTY]]', main)  # removed unconditional canvas mutation
        self.assertIn("front.crtAppearance = back.crtAppearance = poly.crtAppearance", renderer)
        self.assertIn("ordered[j].crtAppearance == ordered[i].crtAppearance", renderer)
        self.assertIn("slab.back.crtAppearance = slab.front.crtAppearance", renderer)

    def test_legacy_scanline_grid_is_client_crop_not_scanout_or_atlas(self):
        renderer = added(H3D, "src/Render/GLScene.cpp")
        self.assertIn("round(abs(uGlassUV.zw*uGlassSurface.zw)*vec2(textureSize(uTexture,0)))", renderer)
        self.assertIn("crtPixel = edge_coord * crtSourceSize", renderer)
        self.assertIn("crtFootprint=fwidth(crtPixel)", renderer)
        self.assertIn("miosSVGScan(crtPixel.y,crtFootprint.y)", renderer)
        self.assertIn("miosLegacyStripe(crtPixel.y,crtFootprint.y)", renderer)
        self.assertIn("miosLegacyStripe(crtPixel.x,crtFootprint.x)", renderer)
        self.assertIn("miosSVGMask(crtPixel,crtFootprint,25,brightFraction)", renderer)
        self.assertIn("C.rgb *= miosLegacyCRTTransmission(row,col,uCrtScanlineWeight,uCrtDotmask)", renderer)
        self.assertIn("(1.0 - 0.6 * depth) / (1.0 + 0.35 * depth)", renderer)
        self.assertNotIn("1.0+0.35*uCrtDotmask", renderer)
        self.assertNotIn("clamp(C.rgb * scan", renderer)
        self.assertIn("ordered[i].crtEnabled && !ordered[i].nativeGlass", renderer)
        self.assertNotIn("gl_FragCoord.y / uSceneScale", renderer)

    def test_unified_owner_off_suppresses_native_and_default_without_touching_peers(self):
        source = added(H3D, "src/main.cpp")
        self.assertIn("!crtOwnerExcluded(id,owner)", source)
        self.assertIn("g_crtPeerDefaultSet?g_crtPeerDefault:g_crtWindows.empty()", source)
        self.assertIn("g_crtOffOwners[id]=owner", source)
        self.assertIn("g_crtWindows.erase(id)", source)
        self.assertIn("fileOff.emplace(id,owner)", source)
        self.assertIn("owner->backend().pid()==pid", source)
        start = source.index("static SCrtOwnerResult changeCrtOwner(")
        end = source.index("static void notifyCrtOwner(", start)
        owner_action = source[start:end]
        self.assertIn('before.enabled?"off":"on"', owner_action)
        self.assertIn('nativeRoomCrt(owner)&&(action=="off"||action=="cycle")', owner_action)
        self.assertIn("::Render::MiosShaderGlass::erase(owner)", owner_action)
        self.assertIn("::Render::MiosShaderGlass::set(owner,true)", owner_action)
        self.assertIn("MIOS_SHADERGLASS_PRESET_API", owner_action)
        self.assertIn("::Render::MiosShaderGlass::setPreset(owner,next)", owner_action)
        self.assertIn("SharedCrtPreset::RoomScanlinesClean ? SharedCrtPreset::NativeCRTGeom", owner_action)
        self.assertIn("if(hasSharedCrtSelection(owner))", source)
        self.assertIn("return sharedCrtPreset(owner)>=SharedCrtPreset::RoomCRTGeom", source)
        self.assertIn("return sharedCrtPreset(owner)==SharedCrtPreset::NativeCRTGeom", source)
        self.assertIn("sharedRoomCrtIndex(selected)%kCrtPresets.size()", source)
        self.assertIn("::Render::MiosShaderGlass::hasSelection(owner)", source)
        self.assertIn("::Render::MiosShaderGlass::selectedPreset(owner)", source)

        self.assertIn("attachedShaderPane(owner)", owner_action)
        self.assertIn("owner->backend().pid()!=pid", owner_action)
        self.assertIn('"inactive"', owner_action)
        self.assertIn('"rejected"', owner_action)
        self.assertNotIn("g_crtWindows.clear()", owner_action)
        self.assertNotIn("g_crtGlobalOn =", owner_action)
        self.assertNotIn("screen_shader", owner_action)
        self.assertIn('"hypr3d", "crt_owner"', source)
        for key in ("result", "enabled", "preset", "mode", "error"):
            self.assertIn(f'lua_setfield(L,-2,"{key}")', source)

    def test_miosd_retries_only_pre_mutation_inactive_room_route(self):
        service = (ROOT / "src/mios-rs/miosd/src/shaderglass.rs").read_text()
        transaction = service.split("let room = format!(", 1)[1].split("let status = ||", 1)[0]
        self.assertIn('p.crt_owner(op,"{id}",{pid})', transaction)
        self.assertIn('local before=owner("status")', transaction)
        self.assertIn('local changed=owner("{action}")', transaction)
        self.assertIn('local after=owner("status")', transaction)
        self.assertIn("after.enabled==changed.enabled", transaction)
        self.assertIn("after.mode==changed.mode", transaction)
        self.assertIn("after.preset==changed.preset", transaction)
        self.assertIn('before.result=="inactive"', transaction)
        self.assertIn('e == "error: MIOS_ROOM_INACTIVE" || e == "MIOS_ROOM_INACTIVE"', transaction)
        self.assertIn("Err(e) => return Err(e)", transaction)

    def test_header_names_the_cause(self):
        head = (ROOT / H3D).read_text().split("\ndiff --git", 1)[0]
        self.assertIn("m_renderingSnapshot", head)
        self.assertIn(SYMBOL, head)


class HdrCopies(unittest.TestCase):
    """A copy of a 16-bit float snapshot stays 16-bit float (measured on b550: 8-bit turns 3.0 into 1.0)."""

    def test_rotated_and_oversized_copies_follow_the_snapshot(self):
        cap = added(H3D, "src/HyprlandCompat/WindowCapture.cpp")
        self.assertIn("out->alloc(W, H, isFp16(fb) ? DRM_FORMAT_ABGR16161616F : DRM_FORMAT_ABGR8888)", cap)
        self.assertIn("bigFp16 != isFp16(fb)", cap, "a format change replaces the oversized window's texture")
        self.assertIn("(fp16 ? GL_RGBA16F : GL_RGBA8)", cap)
        self.assertIn("* (fp16 ? 8 : 4)", cap, "the cleared pixels match the texel size")


class HdrRange(unittest.TestCase):
    """The linear HDR buffer is scRGB: 1.0 is 80 nits and colours outside sRGB are negative. Glass and room bound
    light to the output's peak in that unit, not to 1.0 and not to a ratio of the reference white."""

    BUDGET = "usr/share/mios/hyprland/patches/hyprglass-adaptive-budget.patch"

    def test_the_unit_comes_from_the_buffer_description(self):
        room = added(H3D, "src/main.cpp")
        self.assertIn("v.luminances.max) / v.getTFMaxLuminance()", room)
        self.assertNotIn("/ v.luminances.reference", room)
        glass = added(self.BUDGET, "src/GlassRenderer.cpp")
        self.assertIn("value.getTFMaxLuminance()", glass)
        self.assertEqual(glass.count("hdrCeilingOf(ctx)"), 2, "the blur and the glass program both get the limit")

    def test_glass_adds_no_light_above_its_backdrop(self):
        shader = added(self.BUDGET, "src/Shaders.hpp")
        self.assertIn("color = clamp(color, backdropFloor, backdropPeak);", shader, "feedback stays bounded")
        self.assertIn("hdrCeiling > 1.0 ? -hdrCeiling : 0.0", shader, "SDR keeps its floor of 0")
        self.assertEqual(shader.count("bounded(texture("), 3)


class Ssot(unittest.TestCase):
    def test_patch_trails_the_stack(self):
        patches = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())["desktop"]["hyprland"]["hypr3d"]["patches"]
        self.assertEqual(patches.count(H3D), 1)
        self.assertEqual(patches[patches.index(H3D):], [H3D, "usr/share/mios/hyprland/patches/hypr3d-mios-resample.patch"],
                         "it wraps the capture scope every earlier patch built; the resampler only changes the final draw")
        self.assertTrue((ROOT / H3D).is_file())


if __name__ == "__main__":
    unittest.main()

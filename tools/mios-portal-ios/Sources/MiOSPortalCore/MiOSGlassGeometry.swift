import Foundation

/// Pure-Swift geometry and optical math mirroring Android MiOSGlassGeometry.java and desktop glass:
/// - usr/share/mios/quickshell/GlassSurface.qml (superellipse corner cubic handle)
/// - usr/lib/mios/agent-pipe/mios_pipe/routing/portal_glass.py (bevel offset vector)
/// - usr/lib/mios/agent-pipe/mios_pipe/routing/portal_home.py (hyprglass frost sigma)
public enum MiOSGlassGeometry {
    /// Superellipse corner cubic Bezier handle fraction:
    /// k = (2^(-1/p) - 0.5) / 0.375 for p > 2.0001, else 0 (circular arc).
    public static func superellipseHandle(power: Double) -> Double {
        guard !power.isNaN, power > 2.0001 else {
            return 0.0
        }
        let p = max(2.0, power)
        return (pow(2.0, -1.0 / p) - 0.5) / 0.375
    }

    /// Directional bevel inset shadow/highlight offset vector in points:
    /// dx = -sin(rad) * (bevelSize / 4), dy = cos(rad) * (bevelSize / 4).
    public static func bevelOffset(angleDeg: Double, bevelSizePt: Double) -> (dx: Double, dy: Double) {
        let rad = angleDeg * .pi / 180.0
        let mag = max(0.0, bevelSizePt) / 4.0
        return (dx: -sin(rad) * mag, dy: cos(rad) * mag)
    }

    /// Exact hyprglass frost Gaussian sigma formula shared across desktop, web, Android, and iPhone:
    /// sigma = 4 * max(strength, 0) * sqrt(clamp(iterations, 1, 5)).
    public static func frostSigma(strength: Double, iterations: Double) -> Double {
        let s = max(0.0, strength)
        let it = min(max(iterations, 1.0), 5.0)
        return 4.0 * s * sqrt(it)
    }

    /// Concentric capsule radius matching a floating dock height (56pt -> 28pt).
    public static func dockCapsuleRadius(heightPt: Double) -> Double {
        return max(0.0, heightPt) * 0.5
    }

    /// Scale alpha channel of an ARGB color by factor clamped to 0...1.
    public static func scaleAlpha(_ color: MiOSColorRGBA, factor: Double) -> MiOSColorRGBA {
        let a = (color.argb >> 24) & 0xFF
        let na = UInt32(max(0, min(255, Int((Double(a) * clamp01(factor)).rounded()))))
        return MiOSColorRGBA(argb: (na << 24) | (color.argb & 0x00FF_FFFF))
    }

    /// Replace alpha channel of an ARGB color with alpha (0...1).
    public static func withAlpha(_ color: MiOSColorRGBA, alpha: Double) -> MiOSColorRGBA {
        let na = UInt32(max(0, min(255, Int((clamp01(alpha) * 255.0).rounded()))))
        return MiOSColorRGBA(argb: (na << 24) | (color.argb & 0x00FF_FFFF))
    }

    /// Alpha-composite overlay over base in sRGB space.
    public static func compositeOver(base: MiOSColorRGBA, overlay: MiOSColorRGBA) -> MiOSColorRGBA {
        let oa = Double((overlay.argb >> 24) & 0xFF) / 255.0
        let inv = 1.0 - oa
        let r = clampByte(Int((Double((overlay.argb >> 16) & 0xFF) * oa + Double((base.argb >> 16) & 0xFF) * inv).rounded()))
        let g = clampByte(Int((Double((overlay.argb >> 8) & 0xFF) * oa + Double((base.argb >> 8) & 0xFF) * inv).rounded()))
        let b = clampByte(Int((Double(overlay.argb & 0xFF) * oa + Double(base.argb & 0xFF) * inv).rounded()))
        return MiOSColorRGBA(argb: (UInt32(0xFF) << 24) | (UInt32(r) << 16) | (UInt32(g) << 8) | UInt32(b))
    }

    public static func clamp01(_ value: Double) -> Double {
        if value.isNaN { return 0.0 }
        return max(0.0, min(1.0, value))
    }

    private static func clampByte(_ value: Int) -> Int {
        return max(0, min(255, value))
    }
}

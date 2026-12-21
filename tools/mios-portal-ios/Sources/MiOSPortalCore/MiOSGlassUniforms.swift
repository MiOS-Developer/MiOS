import Foundation

/// Pure-Swift SSOT optical configuration mirroring Android MiOSHyprGlassShader.GlassConfig.
public struct MiOSGlassConfig: Equatable, Sendable {
    public let isDark: Bool
    public let density: Float
    public let cornerPower: Float
    public let edgeThickness: Float
    public let refractionStrength: Float
    public let refractionFlow: Float
    public let refractionSpread: Float
    public let lensDistortion: Float
    public let chromaticAberration: Float
    public let bevelSizePx: Float
    public let bevelAngleDeg: Float
    public let bevelStrength: Float
    public let bevelShadow: Float
    public let fresnelStrength: Float
    public let specularAngleDeg: Float
    public let specularStrength: Float
    public let edgePass: Float
    public let edgePassWidthPx: Float
    public let frostSigmaPx: Float
    public let blurNoise: Float
    public let blurVibrancy: Float
    public let blurVibrancyDarkness: Float
    public let blurContrast: Float
    public let blurBrightness: Float
    public let saturation: Float
    public let brightness: Float
    public let contrast: Float
    public let adaptiveDim: Float
    public let glassOpacity: Float
    public let tintAlpha: Float
    public let glassTint: MiOSColorRGBA
    public let glassFresnel: MiOSColorRGBA
    public let glassBevelLight: MiOSColorRGBA

    public init(
        isDark: Bool,
        density: Float,
        cornerPower: Float,
        edgeThickness: Float,
        refractionStrength: Float,
        refractionFlow: Float,
        refractionSpread: Float,
        lensDistortion: Float,
        chromaticAberration: Float,
        bevelSizePx: Float,
        bevelAngleDeg: Float,
        bevelStrength: Float,
        bevelShadow: Float,
        fresnelStrength: Float,
        specularAngleDeg: Float,
        specularStrength: Float,
        edgePass: Float,
        edgePassWidthPx: Float,
        frostSigmaPx: Float,
        blurNoise: Float,
        blurVibrancy: Float,
        blurVibrancyDarkness: Float,
        blurContrast: Float,
        blurBrightness: Float,
        saturation: Float,
        brightness: Float,
        contrast: Float,
        adaptiveDim: Float,
        glassOpacity: Float,
        tintAlpha: Float,
        glassTint: MiOSColorRGBA,
        glassFresnel: MiOSColorRGBA,
        glassBevelLight: MiOSColorRGBA
    ) {
        self.isDark = isDark
        self.density = density
        self.cornerPower = cornerPowe
        self.edgeThickness = edgeThickness
        self.refractionStrength = refractionStrength
        self.refractionFlow = refractionFlow
        self.refractionSpread = refractionSpread
        self.lensDistortion = lensDistortion
        self.chromaticAberration = chromaticAberration
        self.bevelSizePx = bevelSizePx
        self.bevelAngleDeg = bevelAngleDeg
        self.bevelStrength = bevelStrength
        self.bevelShadow = bevelShadow
        self.fresnelStrength = fresnelStrength
        self.specularAngleDeg = specularAngleDeg
        self.specularStrength = specularStrength
        self.edgePass = edgePass
        self.edgePassWidthPx = edgePassWidthPx
        self.frostSigmaPx = frostSigmaPx
        self.blurNoise = blurNoise
        self.blurVibrancy = blurVibrancy
        self.blurVibrancyDarkness = blurVibrancyDarkness
        self.blurContrast = blurContrast
        self.blurBrightness = blurBrightness
        self.saturation = saturation
        self.brightness = brightness
        self.contrast = contrast
        self.adaptiveDim = adaptiveDim
        self.glassOpacity = glassOpacity
        self.tintAlpha = tintAlpha
        self.glassTint = glassTint
        self.glassFresnel = glassFresnel
        self.glassBevelLight = glassBevelLight
    }
}

/// GPU-uploadable uniform snapshot matching Android MiOSHyprGlassShader.Uniforms 1:1.
/// Keeping this in Foundation allows exact uniform math verification via Linux `swift test`.
public struct MiOSGlassUniformsSnapshot: Equatable, Sendable {
    public let width: Float
    public let height: Float
    public let offsetX: Float
    public let offsetY: Float
    public let scaleX: Float
    public let scaleY: Float
    public let radiusPx: Float
    public let cornerPower: Float
    public let edgeThickness: Float
    public let refractionStrength: Float
    public let refractionFlow: Float
    public let refractionSpread: Float
    public let lensDistortion: Float
    public let chromaticAberration: Float
    public let bevelSize: Float
    public let bevelAngle: Float
    public let bevelStrength: Float
    public let bevelShadow: Float
    public let fresnelStrength: Float
    public let specularAngle: Float
    public let specularStrength: Float
    public let edgeGain: Float
    public let edgePassWidth: Float
    public let frostRadius: Float
    public let noise: Float
    public let saturation: Float
    public let brightness: Float
    public let contrast: Float
    public let vibrancy: Float
    public let vibrancyDarkness: Float
    public let adaptiveDim: Float
    public let glassOpacity: Float
    public let tintAlpha: Float
    public let fillAlpha: Float
    public let outlineAlpha: Float
    public let density: Float
    public let tintColor: MiOSColorRGBA
    public let fillColor: MiOSColorRGBA
    public let fresnelColor: MiOSColorRGBA
    public let bevelColor: MiOSColorRGBA
    public let outlineColor: MiOSColorRGBA

    public static func compute(
        width: Float,
        height: Float,
        offsetX: Float,
        offsetY: Float,
        scaleX: Float,
        scaleY: Float,
        radiusPx: Float,
        config cfg: MiOSGlassConfig,
        fillColor: MiOSColorRGBA,
        fillAlpha: Float,
        outlineColor: MiOSColorRGBA,
        outlineAlpha: Float
    ) -> MiOSGlassUniformsSnapshot {
        let safeWidth = max(1.0, width)
        let safeHeight = max(1.0, height)
        let safeDensity = max(0.5, cfg.density)
        let frostRadius = max(0.0, cfg.frostSigmaPx) * safeDensity
        let brightness = cfg.isDark
            ? max(0.0, cfg.brightness * cfg.blurBrightness)
            : max(0.0, cfg.brightness)
        let contrast = max(0.0, cfg.contrast * cfg.blurContrast)

        return MiOSGlassUniformsSnapshot(
            width: safeWidth,
            height: safeHeight,
            offsetX: offsetX,
            offsetY: offsetY,
            scaleX: scaleX,
            scaleY: scaleY,
            radiusPx: max(0.0, radiusPx),
            cornerPower: max(2.0, cfg.cornerPower),
            edgeThickness: max(0.0, cfg.edgeThickness),
            refractionStrength: max(0.0, cfg.refractionStrength),
            refractionFlow: max(0.0, min(1.0, cfg.refractionFlow)),
            refractionSpread: max(0.0, min(1.0, cfg.refractionSpread)),
            lensDistortion: max(0.0, cfg.lensDistortion),
            chromaticAberration: max(0.0, cfg.chromaticAberration),
            bevelSize: max(0.0, cfg.bevelSizePx),
            bevelAngle: cfg.bevelAngleDeg,
            bevelStrength: max(0.0, cfg.bevelStrength),
            bevelShadow: max(0.0, cfg.bevelShadow),
            fresnelStrength: max(0.0, cfg.fresnelStrength),
            specularAngle: cfg.specularAngleDeg,
            specularStrength: max(0.0, cfg.specularStrength),
            edgeGain: max(0.0, cfg.edgePass),
            edgePassWidth: max(0.0, cfg.edgePassWidthPx),
            frostRadius: frostRadius,
            noise: max(0.0, cfg.blurNoise),
            saturation: max(0.0, cfg.saturation),
            brightness: brightness,
            contrast: contrast,
            vibrancy: max(0.0, cfg.blurVibrancy),
            vibrancyDarkness: max(0.0, min(1.0, cfg.blurVibrancyDarkness)),
            adaptiveDim: max(0.0, min(1.0, cfg.adaptiveDim)),
            glassOpacity: max(0.0, min(1.0, cfg.glassOpacity)),
            tintAlpha: max(0.0, min(1.0, cfg.tintAlpha)),
            fillAlpha: max(0.0, min(1.0, fillAlpha)),
            outlineAlpha: max(0.0, min(1.0, outlineAlpha)),
            density: safeDensity,
            tintColor: cfg.glassTint,
            fillColor: fillColor,
            fresnelColor: cfg.glassFresnel,
            bevelColor: cfg.glassBevelLight,
            outlineColor: outlineColo
        )
    }
}

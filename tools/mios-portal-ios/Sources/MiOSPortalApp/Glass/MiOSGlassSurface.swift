import Metal
import MetalKit
import MiOSPortalCore
import SwiftUI
import UIKit

/// Matches `struct MiOSGlassUniforms` in `Shaders/MiOSHyprGlass.metal` byte-for-byte.
private struct MetalGlassUniforms {
    var uSize: SIMD2<Float>
    var uBackdropOffset: SIMD2<Float>
    var uBackdropScale: SIMD2<Float>
    var uRadius: Float
    var uCornerPower: Float
    var uEdgeThickness: Float
    var uRefractionStrength: Float
    var uRefractionFlow: Float
    var uRefractionSpread: Float
    var uLensDistortion: Float
    var uChromaticAberration: Float
    var uBevelSize: Float
    var uBevelAngle: Float
    var uBevelStrength: Float
    var uBevelShadow: Float
    var uFresnelStrength: Float
    var uSpecularAngle: Float
    var uSpecularStrength: Float
    var uEdgeGain: Float
    var uEdgePassWidth: Float
    var uFrostRadius: Float
    var uNoise: Float
    var uSaturation: Float
    var uBrightness: Float
    var uContrast: Float
    var uVibrancy: Float
    var uVibrancyDarkness: Float
    var uAdaptiveDim: Float
    var uGlassOpacity: Float
    var uTintAlpha: Float
    var uFillAlpha: Float
    var uOutlineAlpha: Float
    var uDensity: Float
    var uTintColor: SIMD4<Float>
    var uFillColor: SIMD4<Float>
    var uFresnelColor: SIMD4<Float>
    var uBevelColor: SIMD4<Float>
    var uOutlineColor: SIMD4<Float>

    init(from snapshot: MiOSGlassUniformsSnapshot) {
        self.uSize = SIMD2(snapshot.width, snapshot.height)
        self.uBackdropOffset = SIMD2(snapshot.offsetX, snapshot.offsetY)
        self.uBackdropScale = SIMD2(snapshot.scaleX, snapshot.scaleY)
        self.uRadius = snapshot.radiusPx
        self.uCornerPower = snapshot.cornerPowe
        self.uEdgeThickness = snapshot.edgeThickness
        self.uRefractionStrength = snapshot.refractionStrength
        self.uRefractionFlow = snapshot.refractionFlow
        self.uRefractionSpread = snapshot.refractionSpread
        self.uLensDistortion = snapshot.lensDistortion
        self.uChromaticAberration = snapshot.chromaticAberration
        self.uBevelSize = snapshot.bevelSize
        self.uBevelAngle = snapshot.bevelAngle
        self.uBevelStrength = snapshot.bevelStrength
        self.uBevelShadow = snapshot.bevelShadow
        self.uFresnelStrength = snapshot.fresnelStrength
        self.uSpecularAngle = snapshot.specularAngle
        self.uSpecularStrength = snapshot.specularStrength
        self.uEdgeGain = snapshot.edgeGain
        self.uEdgePassWidth = snapshot.edgePassWidth
        self.uFrostRadius = snapshot.frostRadius
        self.uNoise = snapshot.noise
        self.uSaturation = snapshot.saturation
        self.uBrightness = snapshot.brightness
        self.uContrast = snapshot.contrast
        self.uVibrancy = snapshot.vibrancy
        self.uVibrancyDarkness = snapshot.vibrancyDarkness
        self.uAdaptiveDim = snapshot.adaptiveDim
        self.uGlassOpacity = snapshot.glassOpacity
        self.uTintAlpha = snapshot.tintAlpha
        self.uFillAlpha = snapshot.fillAlpha
        self.uOutlineAlpha = snapshot.outlineAlpha
        self.uDensity = snapshot.density
        self.uTintColor = snapshot.tintColor.simdFloat4
        self.uFillColor = snapshot.fillColor.simdFloat4
        self.uFresnelColor = snapshot.fresnelColor.simdFloat4
        self.uBevelColor = snapshot.bevelColor.simdFloat4
        self.uOutlineColor = snapshot.outlineColor.simdFloat4
    }
}

/// Shared Metal pipeline and fallback texture cache for two-pass refractive glass rendering.
@MainActo
final class MiOSMetalGlassRenderer: NSObject, MTKViewDelegate {
    let device: MTLDevice?
    private let commandQueue: MTLCommandQueue?
    private let pipelineState: MTLRenderPipelineState?
    private var backdropTexture: MTLTexture?
    private var backdropLogicalSize: CGSize = .zero
    private var fallbackTexture: MTLTexture?
    private var fallbackIsDark: Bool?

    var tokens: MiOSThemeTokens {
        didSet {
            if fallbackIsDark != tokens.isDark {
                fallbackTexture = makeSolidFallbackTexture(color: tokens.palette.pageBg)
                fallbackIsDark = tokens.isDark
            }
        }
    }
    var cornerRadiusPt: Double
    var backdropImage: UIImage? {
        didSet {
            if backdropImage !== oldValue {
                uploadBackdrop(backdropImage)
            }
        }
    }

    init(tokens: MiOSThemeTokens, cornerRadiusPt: Double) {
        self.tokens = tokens
        self.cornerRadiusPt = cornerRadiusPt
        let dev = MTLCreateSystemDefaultDevice()
        self.device = dev
        self.commandQueue = dev?.makeCommandQueue()
        if let dev, let library = dev.makeDefaultLibrary(),
           let vert = library.makeFunction(name: "miosGlassVertex"),
           let frag = library.makeFunction(name: "miosGlassFragment") {
            let desc = MTLRenderPipelineDescriptor()
            desc.vertexFunction = vert
            desc.fragmentFunction = frag
            desc.colorAttachments[0].pixelFormat = .bgra8Unorm
            desc.colorAttachments[0].isBlendingEnabled = true
            desc.colorAttachments[0].rgbBlendOperation = .add
            desc.colorAttachments[0].alphaBlendOperation = .add
            desc.colorAttachments[0].sourceRGBBlendFactor = .one
            desc.colorAttachments[0].destinationRGBBlendFactor = .oneMinusSourceAlpha
            desc.colorAttachments[0].sourceAlphaBlendFactor = .one
            desc.colorAttachments[0].destinationAlphaBlendFactor = .oneMinusSourceAlpha
            self.pipelineState = try? dev.makeRenderPipelineState(descriptor: desc)
        } else {
            self.pipelineState = nil
        }
        super.init()
        self.fallbackTexture = makeSolidFallbackTexture(color: tokens.palette.pageBg)
        self.fallbackIsDark = tokens.isDark
    }

    var isMetalAvailable: Bool {
        device != nil && commandQueue != nil && pipelineState != nil
    }

    private func makeSolidFallbackTexture(color: MiOSColorRGBA) -> MTLTexture? {
        guard let device else { return nil }
        let desc = MTLTextureDescriptor.texture2DDescriptor(
            pixelFormat: .rgba8Unorm,
            width: 2,
            height: 2,
            mipmapped: false
        )
        desc.usage = [.shaderRead]
        guard let tex = device.makeTexture(descriptor: desc) else { return nil }
        let r = UInt8(max(0, min(255, Int((color.red * 255.0).rounded()))))
        let g = UInt8(max(0, min(255, Int((color.green * 255.0).rounded()))))
        let b = UInt8(max(0, min(255, Int((color.blue * 255.0).rounded()))))
        let pixels: [UInt8] = [
            r, g, b, 255, r, g, b, 255,
            r, g, b, 255, r, g, b, 255,
        ]
        tex.replace(
            region: MTLRegionMake2D(0, 0, 2, 2),
            mipmapLevel: 0,
            withBytes: pixels,
            bytesPerRow: 8
        )
        return tex
    }

    private func uploadBackdrop(_ image: UIImage?) {
        guard let device, let cgImage = image?.cgImage else {
            backdropTexture = nil
            backdropLogicalSize = .zero
            return
        }
        let loader = MTKTextureLoader(device: device)
        let options: [MTKTextureLoader.Option: Any] = [
            .SRGB: false,
            .textureUsage: NSNumber(value: MTLTextureUsage.shaderRead.rawValue),
        ]
        backdropTexture = try? loader.newTexture(cgImage: cgImage, options: options)
        backdropLogicalSize = image?.size ?? .zero
    }

    func mtkView(_ view: MTKView, drawableSizeWillChange size: CGSize) {}

    func draw(in view: MTKView) {
        guard let pipelineState,
              let commandQueue,
              let descriptor = view.currentRenderPassDescriptor,
              let drawable = view.currentDrawable,
              let cmdBuffer = commandQueue.makeCommandBuffer() else {
            return
        }
        descriptor.colorAttachments[0].clearColor = MTLClearColor(red: 0, green: 0, blue: 0, alpha: 0)
        descriptor.colorAttachments[0].loadAction = .clea
        descriptor.colorAttachments[0].storeAction = .store

        guard let encoder = cmdBuffer.makeRenderCommandEncoder(descriptor: descriptor) else {
            return
        }

        let scale = Float(max(1.0, view.contentScaleFactor))
        let widthPx = Float(max(1.0, view.drawableSize.width))
        let heightPx = Float(max(1.0, view.drawableSize.height))
        let texture = backdropTexture ?? fallbackTexture ?? makeSolidFallbackTexture(color: tokens.palette.pageBg)
        guard let tex = texture else {
            encoder.endEncoding()
            cmdBuffer.present(drawable)
            cmdBuffer.commit()
            return
        }

        let windowOriginPx: CGPoint
        if let win = view.window {
            let originPt = view.convert(CGPoint.zero, to: win)
            windowOriginPx = CGPoint(x: originPt.x * CGFloat(scale), y: originPt.y * CGFloat(scale))
        } else {
            windowOriginPx = .zero
        }

        let texScaleX: Float
        let texScaleY: Float
        let offsetX: Float
        let offsetY: Float
        if backdropTexture != nil && backdropLogicalSize.width > 1 && backdropLogicalSize.height > 1 {
            texScaleX = Float(tex.width) / Float(backdropLogicalSize.width * CGFloat(scale))
            texScaleY = Float(tex.height) / Float(backdropLogicalSize.height * CGFloat(scale))
            offsetX = Float(windowOriginPx.x)
            offsetY = Float(windowOriginPx.y)
        } else {
            texScaleX = Float(tex.width) / widthPx
            texScaleY = Float(tex.height) / heightPx
            offsetX = 0
            offsetY = 0
        }

        var cfgTokens = tokens
        if abs(cfgTokens.scale - Double(scale)) > 0.01 {
            cfgTokens = MiOSThemeTokens.resolve(
                mode: tokens.isDark ? .dark : .light,
                systemIsDark: tokens.isDark,
                reducedTransparency: tokens.reducedTransparency,
                scale: Double(scale)
            )
        }

        let snapshot = MiOSGlassUniformsSnapshot.compute(
            width: widthPx,
            height: heightPx,
            offsetX: offsetX,
            offsetY: offsetY,
            scaleX: texScaleX,
            scaleY: texScaleY,
            radiusPx: Float(cornerRadiusPt) * scale,
            config: cfgTokens.toGlassConfig(),
            fillColor: cfgTokens.palette.glassFill,
            fillAlpha: Float(cfgTokens.optics.fillPct) / 100.0,
            outlineColor: cfgTokens.palette.glassOutline,
            outlineAlpha: Float(cfgTokens.optics.outlinePct) / 100.0
        )
        var uniforms = MetalGlassUniforms(from: snapshot)

        encoder.setRenderPipelineState(pipelineState)
        encoder.setVertexBytes(&uniforms, length: MemoryLayout<MetalGlassUniforms>.stride, index: 0)
        encoder.setFragmentBytes(&uniforms, length: MemoryLayout<MetalGlassUniforms>.stride, index: 0)
        encoder.setFragmentTexture(tex, index: 0)
        encoder.drawPrimitives(type: .triangleStrip, vertexStart: 0, vertexCount: 4)
        encoder.endEncoding()
        cmdBuffer.present(drawable)
        cmdBuffer.commit()
    }
}

private struct MiOSMetalGlassView: UIViewRepresentable {
    let tokens: MiOSThemeTokens
    let cornerRadiusPt: Double
    let backdropImage: UIImage?

    func makeCoordinator() -> MiOSMetalGlassRenderer {
        MiOSMetalGlassRenderer(tokens: tokens, cornerRadiusPt: cornerRadiusPt)
    }

    func makeUIView(context: Context) -> MTKView {
        let view = MTKView(frame: .zero, device: context.coordinator.device)
        view.isOpaque = false
        view.backgroundColor = .clea
        view.colorPixelFormat = .bgra8Unorm
        view.framebufferOnly = true
        view.enableSetNeedsDisplay = true
        view.isPaused = true
        view.delegate = context.coordinato
        context.coordinator.backdropImage = backdropImage
        view.setNeedsDisplay()
        return view
    }

    func updateUIView(_ view: MTKView, context: Context) {
        context.coordinator.tokens = tokens
        context.coordinator.cornerRadiusPt = cornerRadiusPt
        context.coordinator.backdropImage = backdropImage
        view.setNeedsDisplay()
    }
}

/// Floating MiOS glass surface backed by the two-pass Metal `MiOSHyprGlass.metal` shader.
/// Automatically falls back to the SSOT solid glass surface when reduced transparency is enabled
/// or Metal is unavailable (e.g. headless software preview environments).
struct MiOSGlassSurface<Content: View>: View {
    let tokens: MiOSThemeTokens
    let cornerRadiusPt: Double
    let backdropImage: UIImage?
    let content: Content

    init(
        tokens: MiOSThemeTokens,
        cornerRadiusPt: Double? = nil,
        backdropImage: UIImage?,
        @ViewBuilder content: () -> Content
    ) {
        self.tokens = tokens
        self.cornerRadiusPt = cornerRadiusPt ?? tokens.cornerRadiusPt
        self.backdropImage = backdropImage
        self.content = content()
    }

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: cornerRadiusPt, style: .continuous)
        content
            .background {
                if tokens.reducedTransparency || UIAccessibility.isReduceTransparencyEnabled {
                    shape
                        .fill(tokens.palette.surfaceSolid.swiftUIColor)
                        .overlay(
                            shape.strokeBorder(
                                tokens.palette.glassOutline.swiftUIColor,
                                lineWidth: max(1.0, tokens.focusWidthPt * 0.5)
                            )
                        )
                } else {
                    ZStack {
                        shape.fill(tokens.palette.glassFill.swiftUIColor)
                        MiOSMetalGlassView(
                            tokens: tokens,
                            cornerRadiusPt: cornerRadiusPt,
                            backdropImage: backdropImage
                        )
                        .clipShape(shape)
                    }
                    .overlay(
                        shape.strokeBorder(
                            tokens.palette.glassOutline.swiftUIColor,
                            lineWidth: max(0.5, 1.0 / max(1.0, tokens.scale))
                        )
                    )
                }
            }
            .shadow(
                color: tokens.palette.glassElevationShadow.swiftUIColor,
                radius: tokens.shadowBlurPt * 0.5,
                x: 0,
                y: tokens.shadowYPt * 0.5
            )
    }
}

// AI-hint: Draws the real capture glow over a dark and a light background and checks its pixels.
// AI-related: src/mios-rs/mios-tests/src/dock_and_shell_qml/app_menus.rs, usr/share/mios/quickshell/CaptureGlow.qml
import QtQuick
import QtTest
import "SHELL" as MiOS

Item {
    width: 200; height: 120
    Rectangle {
        id: background
        anchors.fill: parent
        MiOS.CaptureGlow {
            id: glow
            windowWidth: 160; windowHeight: 80; rounding: 12
            glowWidth: 4; bloomWidth: 20; shadowOpacity: 0.28; phase: 0
            paletteStops: ["#FF0000", "#0000FF", "#00FF00"]
        }
    }
    Canvas { id: canvas; width: 200; height: 120; visible: false; renderStrategy: Canvas.Immediate }
    TestCase {
        when: windowShown
        property int shots: 0
        property var kept: []
        function pixels(item) {   // (x, y) => [r, g, b, a]
            const file = Qt.resolvedUrl("shot" + ++shots + ".png")
            let done = false
            item.grabToImage(result => { kept.push(result); done = result.saveToFile(file) })
            tryVerify(() => done)
            canvas.loadImage(file)
            tryVerify(() => canvas.isImageLoaded(file))
            const ctx = canvas.getContext("2d")
            ctx.clearRect(0, 0, 200, 120)
            ctx.drawImage(file, 0, 0)
            const data = ctx.getImageData(0, 0, 200, 120).data
            return (x, y) => [0, 1, 2, 3].map(i => data[(y * 200 + x) * 4 + i])
        }
        function test_glow() {
            compare([glow.width, glow.height], [200, 120])
            const red = pixels(glow), alpha = (x, y) => red(x, y)[3]
            for (const at of [[100, 60], [100, 21], [100, 0], [0, 60], [199, 60]]) compare(alpha(...at), 0, "alpha at " + at)
            let most = 0
            for (let y = 0; y < 120; y++) for (let x = 0; x < 200; x++) most = Math.max(most, alpha(x, y))
            verify(most > 0 && most <= 72, "strongest " + most)
            verify(alpha(100, 19) < alpha(100, 14) && alpha(100, 14) > alpha(100, 8) && alpha(100, 8) > alpha(100, 2))
            verify(red(100, 18)[0] > red(100, 18)[2])
            for (const shade of [32, 224]) {   // blended over what is behind, not an opaque or dark outline
                background.color = Qt.rgba(shade / 255, shade / 255, shade / 255, 1)
                const both = pixels(background)
                for (const y of [0, 2, 8, 14, 19, 21]) {
                    const over = red(100, y), seen = both(100, y)
                    for (let c = 0; c < 3; c++) fuzzyCompare(seen[c], (over[c] * over[3] + shade * (255 - over[3])) / 255, 3)
                    compare(seen[3], 255)
                }
            }
            glow.phase = 1 / 3
            const blue = pixels(glow)
            verify(blue(100, 18)[2] > blue(100, 18)[0])
        }
    }
}

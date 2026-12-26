.pragma library
// AI-hint: Shared QML helper normalizing HDR SDR-boost brightness to 0-100% over native hdr_sdr_range [min, max] and converting slider percent back to raw backend --sdr-brightness.
// AI-related: usr/share/mios/quickshell/Config.qml, usr/share/mios/quickshell/PanelWindow.qml, usr/share/mios/displays/Displays.qml

function clamp01(v) {
    return Math.max(0, Math.min(1, v))
}

function validRange(range) {
    return !!(range && typeof range.min === "number" && typeof range.max === "number"
        && isFinite(range.min) && isFinite(range.max) && range.max > range.min)
}

function normalizeHdr(raw, range) {
    if (typeof raw !== "number" || !isFinite(raw) || !validRange(range)) return null
    const fraction = clamp01((raw - range.min) / (range.max - range.min))
    return {
        kind: "hdr",
        mode: "HDR",
        percent: Math.round(fraction * 100),
        fraction: fraction,
        raw: raw
    }
}

function percentToRaw(percent, range) {
    if (typeof percent !== "number" || !isFinite(percent) || !validRange(range)) return null
    const pct = Math.max(0, Math.min(100, percent))
    return Math.round((range.min + (pct / 100) * (range.max - range.min)) * 100) / 100
}

function normalizeOutput(output) {
    if (!output || output.disabled) return null
    const hdr = output.hdr
    if (hdr && typeof hdr.sdr_brightness === "number" && isFinite(hdr.sdr_brightness)) {
        return normalizeHdr(hdr.sdr_brightness, output.hdr_sdr_range)
    }
    if (typeof output.backlight_percent === "number" && isFinite(output.backlight_percent)) {
        const pct = Math.max(0, Math.min(100, Math.round(output.backlight_percent)))
        return {
            kind: "backlight",
            mode: "SDR",
            percent: pct,
            fraction: pct / 100,
            raw: output.backlight_percent
        }
    }
    return null
}

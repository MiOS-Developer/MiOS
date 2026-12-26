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
    if (output.color_mode === "HDR") {
        const hdr = output.hdr
        if (!hdr || typeof hdr !== "object" || typeof hdr.sdr_brightness !== "number"
            || !isFinite(hdr.sdr_brightness) || typeof hdr.bitdepth !== "number" || hdr.bitdepth !== 10
            || typeof hdr.cm !== "string" || (hdr.cm !== "hdr" && hdr.cm !== "hdredid")) return null
        return normalizeHdr(hdr.sdr_brightness, output.hdr_sdr_range)
    }
    if (output.color_mode === "SDR") {
        if (output.hdr !== null && output.hdr !== undefined) return null
        if (typeof output.backlight_percent === "number" && isFinite(output.backlight_percent)
            && output.backlight_percent >= 0 && output.backlight_percent <= 100) {
            const pct = Math.round(output.backlight_percent)
            return {
                kind: "backlight",
                mode: "SDR",
                percent: pct,
                fraction: pct / 100,
                raw: output.backlight_percent
            }
        }
    }
    return null
}

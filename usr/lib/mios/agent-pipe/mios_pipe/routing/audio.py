# AI-hint: OpenAI-compatible local audio bridge (/v1/audio/speech -> local Piper TTS, /v1/audio/transcriptions -> local Whisper STT) resolving endpoints strictly from SSOT mios.toml [ports]/[network].
# AI-doc: usr/share/doc/mios/manual/ch79-streaming-tts-piper.md

from __future__ import annotations

import logging
import os
from mios_pipe.kernel.config import env_str   # noqa: E402
from typing import Any

import httpx
from fastapi import APIRouter, Request
from fastapi.responses import JSONResponse, Response

from mios_config import _toml_section

log = logging.getLogger("mios-agent-pipe")

audio_router = APIRouter()


def _resolve_audio_base(url_env: str, port_env: str, port_key: str) -> str:
    override = env_str(url_env, "").strip()
    if override:
        return override.rstrip("/")
    net = _toml_section("network")
    loopback = (
        env_str("MIOS_NETWORK_LOOPBACK", "").strip()
        or (str(net.get("loopback") or "").strip() if isinstance(net, dict) else "")
        or "127.0.0.1"
    )
    raw_port = env_str(port_env, "").strip()
    port = int(raw_port) if raw_port.isdigit() else None
    if not port:
        ports = _toml_section("ports")
        val = ports.get(port_key) if isinstance(ports, dict) else None
        if isinstance(val, int) and val > 0:
            port = val
    if not port:
        return ""
    return f"http://{loopback}:{port}"


def _default_piper_voice() -> str:
    env_voice = env_str("MIOS_SERVICES_PIPER_VOICE", "").strip()
    if env_voice:
        return env_voice
    services = _toml_section("services")
    if isinstance(services, dict):
        piper = services.get("piper")
        if isinstance(piper, dict) and str(piper.get("voice") or "").strip():
            return str(piper["voice"]).strip()
    return ""


@audio_router.post("/v1/audio/speech")
async def audio_speech(request: Request) -> Any:
    """OpenAI-compatible TTS endpoint bridging to the local Piper service."""
    base = _resolve_audio_base("MIOS_PIPER_URL", "MIOS_PORTS_PIPER", "piper")
    if not base:
        return JSONResponse(status_code=503, content={"error": {
            "message": "Local Piper TTS service port is not configured in SSOT",
            "type": "server_error", "code": "tts_unavailable"}})
    try:
        body = await request.json()
    except Exception:
        return JSONResponse(status_code=400, content={"error": {
            "message": "invalid JSON body", "type": "invalid_request_error"}})
    text = str((body or {}).get("input") or (body or {}).get("text") or "").strip()
    if not text:
        return JSONResponse(status_code=400, content={"error": {
            "message": "'input' text is required", "type": "invalid_request_error"}})
    voice = str((body or {}).get("voice") or "").strip()
    default_voice = _default_piper_voice()
    # Open WebUI sends generic OpenAI default voice names ("alloy", etc.) when
    # unconfigured; pass the voice only if it looks like a Piper voice id (has
    # a hyphen/underscore locale tag) or fall back to the SSOT baked voice.
    payload: dict[str, Any] = {"text": text}
    if voice and ("-" in voice or "_" in voice):
        payload["voice"] = voice
    elif default_voice:
        payload["voice"] = default_voice

    try:
        async with httpx.AsyncClient(timeout=30.0) as client:
            r = await client.post(f"{base}/synthesize", json=payload)
        if r.status_code != 200 or not r.content:
            return JSONResponse(status_code=502, content={"error": {
                "message": f"Local Piper TTS synthesis failed (HTTP {r.status_code})",
                "type": "server_error", "code": "tts_failed"}})
        return Response(content=r.content, media_type="audio/wav")
    except Exception as exc:
        log.warning("audio/speech proxy to Piper failed: %s", type(exc).__name__)
        return JSONResponse(status_code=502, content={"error": {
            "message": "Local Piper TTS service is unavailable",
            "type": "server_error", "code": "tts_unavailable"}})


@audio_router.post("/v1/audio/transcriptions")
async def audio_transcriptions(request: Request) -> Any:
    """OpenAI-compatible STT endpoint bridging to the local whisper.cpp service."""
    base = _resolve_audio_base("MIOS_WHISPER_URL", "MIOS_PORTS_WHISPER", "whisper")
    if not base:
        return JSONResponse(status_code=503, content={"error": {
            "message": "Local Whisper STT service port is not configured in SSOT",
            "type": "server_error", "code": "stt_unavailable"}})
    try:
        form = await request.form()
    except Exception:
        return JSONResponse(status_code=400, content={"error": {
            "message": "multipart/form-data body is required",
            "type": "invalid_request_error"}})
    upload = form.get("file")
    if upload is None or not hasattr(upload, "read"):
        return JSONResponse(status_code=400, content={"error": {
            "message": "'file' upload field is required",
            "type": "invalid_request_error"}})
    audio_bytes = await upload.read()
    if not audio_bytes:
        return JSONResponse(status_code=400, content={"error": {
            "message": "empty audio file", "type": "invalid_request_error"}})
    language = str(form.get("language") or "").strip()
    response_format = str(form.get("response_format") or "json").strip().lower()
    data: dict[str, str] = {"response_format": "json"}
    if language:
        data["language"] = language
    files = {
        "file": (
            getattr(upload, "filename", None) or "audio.wav",
            audio_bytes,
            getattr(upload, "content_type", None) or "audio/wav",
        )
    }
    try:
        async with httpx.AsyncClient(timeout=60.0) as client:
            r = await client.post(f"{base}/inference", data=data, files=files)
        if r.status_code != 200:
            return JSONResponse(status_code=502, content={"error": {
                "message": f"Local Whisper STT failed (HTTP {r.status_code})",
                "type": "server_error", "code": "stt_failed"}})
        parsed = r.json()
        text = str(parsed.get("text") or "").strip() if isinstance(parsed, dict) else ""
        if response_format == "text":
            return Response(content=text, media_type="text/plain")
        return JSONResponse(content={"text": text})
    except Exception as exc:
        log.warning("audio/transcriptions proxy to Whisper failed: %s", type(exc).__name__)
        return JSONResponse(status_code=502, content={"error": {
            "message": "Local Whisper STT service is unavailable",
            "type": "server_error", "code": "stt_unavailable"}})

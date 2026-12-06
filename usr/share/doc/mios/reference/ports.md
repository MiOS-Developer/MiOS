<!-- AI-hint: Machine-generated reference documentation for MiOS host and container port allocations, derived directly from mios.toml [ports] and [ports.categories]. -->

# MiOS Port Allocations

This document is derived directly from `usr/share/mios/mios.toml`.

<!-- MIOS-GEN:ports -->
| Category | Service | Port |
|---|---|---|
| admin | ssh | 8100 |
| admin | cockpit | 8110 |
| admin | cockpit_link | 8120 |
| admin | ssh_ca | 8130 |
| admin | cockpit_internal (pinned) | 9090 |
| admin | ssh_wsl (pinned) | 22 |
| agent | agent_pipe | 8700 |
| agent | mcp_gateway | 8710 |
| agent | hermes | 8720 |
| agent | portal_tailnet | 8730 |
| agent | daemon_agent | 8740 |
| agent | model_router | 8750 |
| agent | arbiter | 8760 |
| agent | mcp | 8770 |
| agent | opencode_gateway | 8780 |
| agent | agent_share | 8790 |
| audio | whisper | 8178 |
| audio | piper | 8179 |
| bridge | oscontrol | 8950 |
| cluster | k3s_api | 8450 |
| cluster | ceph_dashboard | 8460 |
| cluster | radosgw | 8470 |
| cluster | headlamp | 8480 |
| cluster | kube_vip_metrics | 8490 |
| cluster | k3s_etcd (pinned) | 2379 |
| cluster | k3s_etcd_peer (pinned) | 2380 |
| cluster | k3s_vxlan (pinned) | 8472 |
| cluster | k3s_kubelet (pinned) | 10250 |
| data | pgvector | 8600 |
| data | login_db | 8610 |
| data | pgvector_internal (pinned) | 5432 |
| desktop | rdp | 8300 |
| desktop | ttyd_bash | 8310 |
| desktop | ttyd_powershell | 8320 |
| desktop | open_terminal | 8330 |
| desktop | rdp_gnome | 8340 |
| desktop | vnc | 8350 |
| desktop | vnc_live | 8360 |
| desktop | windows_rdp (pinned) | 3389 |
| devtools | code_server | 8900 |
| devtools | devpod_agent | 8910 |
| devtools | ide_ssh | 8920 |
| edge | adguard_ui | 8050 |
| edge | adguard_dns (pinned) | 53 |
| edge | headscale (pinned) | 8085 |
| edge | tailnet_https (pinned) | 443 |
| forge | forge_http | 8400 |
| forge | forge_ssh | 8410 |
| forge | registry | 8420 |
| forge | registry_internal (pinned) | 5000 |
| inference | llm_light | 8500 |
| inference | cpu_node | 8510 |
| inference | llm_heavy | 8520 |
| inference | llm_distributed | 8530 |
| inference | llm_igpu | 8540 |
| inference | rpc_igpu | 8550 |
| inference | igpu (pinned) | 11436 |
| inference | win_llm_light (pinned) | 11450 |
| login | login_db_api | 8660 |
| login | login_db_vote | 8670 |
| login | login_db_vote_peer | 8680 |
| node | field_live_chat | 8642 |
| node | node | 8650 |
| sidecar | guacd | 8560 |
| sidecar | redis | 8565 |
| sidecar | otelcol_otlp | 8575 |
| sidecar | otelcol_ui | 8580 |
| sidecar | pxe_hub_api | 8585 |
| sidecar | chrome_cdp (pinned) | 9222 |
| sidecar | chrome_cdp_worker (pinned) | 9223 |
| stream | sunshine_https | 47984 |
| stream | sunshine | 47989 |
| stream | sunshine_web | 47990 |
| stream | sunshine_video | 47998 |
| stream | sunshine_control | 47999 |
| stream | sunshine_audio | 48000 |
| stream | sunshine_rtsp | 48010 |
| stream | steam_stream_udp (pinned) | 27031 |
| stream | steam_remote_play (pinned) | 27036 |
| stream | steam_stream_tcp (pinned) | 27037 |
| webtools | searxng | 8800 |
| webtools | crawl4ai | 8810 |
| webtools | firecrawl | 8820 |
| webtools | crawl4ai_internal (pinned) | 11235 |
| webtools | firecrawl_internal (pinned) | 3002 |
| webui | open_webui | 8200 |
| webui | hermes_dashboard | 8210 |
| webui | guacamole_web | 8220 |
| webui | open_webui_app | 8230 |
| webui | open_webui_tailnet | 8240 |

<!-- derived from usr/share/mios/mios.toml [ports.categories] -->
<!-- /MIOS-GEN:ports -->

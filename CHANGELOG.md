# Changelog

## 0.2.0 - 2026-12-09

### Added

- `cloudflared:enable --public` to open the tunnel to anyone with the link and remove the allowed emails without a question.
- `CLOUDFLARED_DOMAIN` is documented, and `CloudflaredConfig::domain` is public.

### Changed

- `Tunnel::url()` and `Tunnel::is_running()` answer in every process of the application, so a console command or a queue worker reads the tunnel that the server runs. Before, they answered only inside that server.
- `cloudflared:enable` without `--allow` asks before it removes the allowed emails of an earlier run, and keeps them when you decline or when nobody can answer. Before, it removed them and warned afterwards.
- `qrcode` is updated to 0.15.

### Fixed

- A `cloudflared` that started after a crashed server last recorded its status is no longer stopped as that server's leftover, on Linux and macOS.
- An application's own trusted proxies are recognised by their value instead of by their debug output.

## 0.1.0 - 2026-12-07

### Added

- Cloudflare Quick Tunnels that open with `laravel dev` and `laravel serve` in the `local` environment, and reopen when `cloudflared` exits.
- `cloudflared:enable`, `cloudflared:disable`, `cloudflared:status` and `cloudflared:share` commands. They print the address on standard output, and `cloudflared:status` exits with 1 unless the tunnel is open.
- `cloudflared:enable --allow` to let only listed emails open the tunnel. The command warns when a later run removes the list.
- `cloudflared:enable --vite` to share Vite's dev server through the tunnel.
- `TunnelOpened` and `TunnelClosed` events, and an injectable `Tunnel`.
- The address is announced after it resolves in DNS.
- Server-Sent Events stream through the tunnel as gzip flushed after every event. `CLOUDFLARED_SSE=false` turns this off.
- `cloudflared` stops gracefully, and one left running by a crashed server is stopped when the next server starts.
- One server owns the tunnel through a lock file, and a second server takes over when the first one stops.
- `cloudflared` runs with its own configuration file instead of `~/.cloudflared/config.yml`.
- Settings that can't be read keep the tunnel closed.
- `CLOUDFLARED_BINARY`, `CLOUDFLARED_PROTOCOL`, `CLOUDFLARED_RESTART_SECONDS`, `CLOUDFLARED_ENABLE_WAIT_SECONDS`, `CLOUDFLARED_DNS_CHECK`, `CLOUDFLARED_DNS_WAIT_SECONDS` and `CLOUDFLARED_TRUST_PROXIES` options.
- Outside the `local` environment only the injectable `Tunnel` is registered.

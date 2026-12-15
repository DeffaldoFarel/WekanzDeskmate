# Deploy deskmate-server (F1-15b)

Target host: VPS publik (saat ini 43.129.52.52). Konvensi folder bersih:

- binary:   /usr/local/bin/deskmate-server
- config:   /etc/deskmate/server.env  (key=value, mode 0600, owner deskmate)
- seed:     /etc/deskmate/server-seed (64 hex Ed25519 seed, mode 0600, owner deskmate — RAHASIA, jangan pernah tercetak di log)
- stateDir: /var/lib/deskmate
- unit:     deploy/deskmate-server.service

## Seed & pin (X-7)

Server WAJIB punya identity agar bisa menandatangani balasan (REGISTER_OK/LOOKUP_OK/PEER_ADDR/RELAY_OK/RELAY_ATTACH). Generate sekali:

    openssl rand -hex 32 > /etc/deskmate/server-seed   # lalu chmod 600, chown deskmate

Turunkan pubkey (64 hex) untuk di-pin di config klien:

    printf %s 302e020100300506032b657004220420 > /tmp/k.hex
    cat /etc/deskmate/server-seed >> /tmp/k.hex
    xxd -r -p /tmp/k.hex > /tmp/k.der
    openssl pkey -inform DER -in /tmp/k.der -pubout -outform DER 2>/dev/null | tail -c 32 | od -An -tx1 | tr -d " \n"

server.env contoh:

    DESKMATE_LOG=info
    DESKMATE_SERVER_PUBKEY=<64 hex pubkey server>

Klien (host/viewer) resolve config dari env -> config.toml -> build-time -> fallback lokal. Di LAN lokal, env DESKMATE_SERVER=127.0.0.1:21116 + DESKMATE_SERVER_PUBKEY=<pubkey> sudah cukup.

## Unit & lifecycle

    sudo cp deploy/deskmate-server.service /etc/systemd/system/
    sudo systemctl daemon-reload
    sudo systemctl enable --now deskmate-server
    sudo journalctl -u deskmate-server -f

## Verifikasi dari luar

    nc -vz <ip-vps> 21117        # TCP relay terbuka
    # UDP 21116: REGISTER dari host uji harus terlihat di journal;
    # host uji di LAN jalan dengan DESKMATE_SERVER=<ip>:21116 + pin pubkey server.

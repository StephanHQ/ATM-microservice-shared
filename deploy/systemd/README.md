# systemd deployment

Production deployment of the ATM Nautilus live trading service on a Linux
VPS (Ubuntu 22.04+ or Debian 12+ tested). For local dev / backtest the
existing [`docker-compose.yaml`](../../docker-compose.yaml) still works —
this directory is for **live trading on a server**.

## One-time host setup

```bash
# 1. Create the unprivileged service user.
sudo useradd --system --no-create-home --shell /usr/sbin/nologin atm

# 2. Lay out paths.
sudo mkdir -p /opt/atm /etc/atm /var/log/atm
sudo chown atm:atm /var/log/atm
sudo chmod 750 /var/log/atm

# 3. Install Redis (the service expects redis.service to be available).
sudo apt update && sudo apt install -y redis-server
sudo systemctl enable --now redis-server.service

# 4. Install Rust + build the binary.
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
git clone https://github.com/StephanHQ/ATM-microservice-shared.git /opt/atm
sudo chown -R atm:atm /opt/atm
cd /opt/atm/services/nautilus_service
sudo -u atm cargo build --release --bin nautilus_service
```

## Secrets

```bash
sudo install -m 600 -o root -g atm \
    /opt/atm/deploy/systemd/secrets.env.example \
    /etc/atm/secrets.env
sudo -e /etc/atm/secrets.env   # fill in real Bybit credentials
```

The trading API key needs **Read + Write** permissions only; create a
**separate** Bybit API key with **Withdraw-only** for the cold-wallet
sweeper. Whitelist your cold address in Bybit's UI *first* — withdrawals
to non-whitelisted addresses are rejected.

## Production config

Copy the live `node.toml` to `/etc/atm/node.toml` and adjust per host. See
[`services/nautilus_service/config/`](../../services/nautilus_service/config/)
for the structure.

```bash
sudo install -m 644 -o root -g atm \
    /opt/atm/services/nautilus_service/config/node.toml \
    /etc/atm/node.toml
```

## Install + enable the unit

```bash
sudo install -m 644 \
    /opt/atm/deploy/systemd/atm-nautilus.service \
    /etc/systemd/system/atm-nautilus.service

sudo systemctl daemon-reload
sudo systemctl enable atm-nautilus.service
sudo systemctl start  atm-nautilus.service
```

## Operations

```bash
# Live status + recent log
sudo systemctl status atm-nautilus
sudo journalctl -u atm-nautilus -f

# Application logs (separate from journald)
tail -f /var/log/atm/nautilus.log /var/log/atm/nautilus.err

# Restart manually after config change
sudo systemctl restart atm-nautilus

# Stop trading entirely (kill switch via systemctl)
sudo systemctl stop atm-nautilus

# Operator kill switch via Redis (live, no restart)
redis-cli PUBLISH risk_guard:trip "manual operator stop"
# Resume (after investigation)
redis-cli PUBLISH risk_guard:reset "operator override"
```

## Behaviour on crash

- `Restart=always` + `RestartSec=300` — systemd waits **5 minutes** before
  relaunching after any crash. This prevents tight crash loops from
  burning through API rate limits or flooding logs.
- `StartLimitBurst=5` / `StartLimitIntervalSec=3600` — after 5 crashes in
  one hour the unit goes to `failed` state and stays down. An operator
  must investigate and `systemctl reset-failed && systemctl start` to
  resume.

## Behaviour on shutdown

- `KillSignal=SIGTERM` + `TimeoutStopSec=60` — graceful shutdown sends
  `SIGTERM` and gives the process up to 60s to flush state to Redis,
  cancel open bracket orders, and close any open positions before
  systemd sends `SIGKILL`.

## Verification (post-install smoke test)

```bash
# 1. Process is running
sudo systemctl is-active atm-nautilus            # → active

# 2. Restart-after-crash works
sudo pkill -KILL nautilus_service
sleep 305 && sudo systemctl is-active atm-nautilus  # → active again

# 3. Logs are flowing
sudo journalctl -u atm-nautilus --since="1 minute ago" | grep "Trader started"
```

## Optional: logrotate

To keep `/var/log/atm/*.log` from growing without bound:

```bash
sudo tee /etc/logrotate.d/atm-nautilus > /dev/null <<'EOF'
/var/log/atm/*.log /var/log/atm/*.err {
    weekly
    rotate 30
    compress
    delaycompress
    missingok
    notifempty
    create 640 atm atm
    sharedscripts
    postrotate
        systemctl reload atm-nautilus 2>/dev/null || true
    endscript
}
EOF
```

# stationd autostart

`S96stationd` takes Quasar Bridge's boot slot. It runs stationd under a
respawn loop (backoff up to 60 s), copy-truncates `stationd.log` into
`stationd.log.1` once it passes 1 MB (checked at each start and every 10 min),
and starts Bridge instead if stationd is missing or does not listen on
127.0.0.1:8443 within 15 s.

Install from the host (Bridge's hook is kept as `/etc/init.d/quasar-bridge`):

    sh stationd/deploy/install.sh -p 2222 -i station_ed25519 root@SPEAKER

On the speaker:

    /etc/init.d/S96stationd start|stop|restart|status
    /etc/init.d/S96stationd bridge     # switch to Bridge; persists across reboots
    /etc/init.d/S96stationd stationd   # switch back to stationd

# Yandex network block

`S71netblock` runs before the Yandex daemons start and cuts the speaker off
from Yandex, so it cannot report home, fetch updates or take cloud commands:

- iptables and ip6tables REJECT output to the AS13238 prefixes in
  `yandex-nets` (installed to `/data/opt/netblock/`), IPv6 included;
- unbound answers NXDOMAIN for Yandex zones and forwards only to the DHCP
  (router) servers instead of Yandex DNS. It rewrites `/data/unbound.conf.head`
  and keeps the original as `/data/unbound.conf.head.yandex`;
- `scbh.yandex.net` resolves to 127.0.0.1, where inetd answers 204: maind's
  InternetWatcher bounces Wi-Fi, and may reboot the speaker, while its
  `generate_204` check fails;
- inbound TCP 1961 (the Yandex app's local control) is refused except on
  loopback.

`install.sh` also switches chrony from `ntp.yantp.net` to `ru.pool.ntp.org`.
LAN, loopback, providers, Home Assistant, RSS and radio are not touched.

    /etc/init.d/S71netblock start|stop|status

To refresh `yandex-nets`, take the prefixes announced by AS13238 from
`https://stat.ripe.net/data/announced-prefixes/data.json?resource=AS13238`.

Undo: `/etc/init.d/S71netblock stop`, then remove `/etc/init.d/S71netblock`
and put `pool ntp.yantp.net iburst` back into `/etc/chrony.conf` (rootfs rw).

# Uninstall

Uninstall stationd (Bridge boots as before):

    mount -o remount,rw / && mv /etc/init.d/quasar-bridge /etc/init.d/S96quasar-bridge \
      && rm /etc/init.d/S96stationd; sync; mount -o remount,ro /

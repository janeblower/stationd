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

Uninstall (Bridge boots as before):

    mount -o remount,rw / && mv /etc/init.d/quasar-bridge /etc/init.d/S96quasar-bridge \
      && rm /etc/init.d/S96stationd; sync; mount -o remount,ro /

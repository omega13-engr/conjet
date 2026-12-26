#!/bin/sh
# The read-only Lima seed is regenerated on every boot. Never source its
# environment file or execute values derived from a host mount path.
set -eu
export PATH=/usr/sbin:/usr/bin:/sbin:/bin
seed=/mnt/lima-cidata
mkdir -p "$seed" /run/sshd /run/lock
mount -t iso9660 -o ro,nosuid,nodev,noexec /dev/sr0 "$seed"
value() { sed -n "s/^LIMA_CIDATA_$1=//p" "$seed/lima.env"; }
iid=$(value IID)
[ -n "$iid" ] && [ "$(value USER)" = conjet ] && [ "$(value UID)" = 1000 ] || exit 1
ip link set lo up
ip addr add "$(value SLIRP_IP_ADDRESS)/24" dev eth0
echo 1 > /proc/sys/net/ipv4/conf/eth0/arp_notify
ip link set eth0 up
ip route add default via "$(value SLIRP_GATEWAY)"
printf 'nameserver %s\n' "$(value SLIRP_DNS)" > /run/resolv.conf
echo 1 > /proc/sys/net/ipv4/ip_forward
echo 1 > /proc/sys/kernel/dmesg_restrict
echo 2 > /proc/sys/kernel/kptr_restrict

if [ ! -s /etc/machine-id ]; then
    tr -d '-' < /proc/sys/kernel/random/uuid > /etc/machine-id
fi

# Only the profile's public key is in user-data. Host keys are unique per
# persistent disk. No passwords, root logins, home shares or host SSH agent.
sed -nE '/^[[:space:]]*ssh-authorized-keys:$/,/^[[:space:]]*[^[:space:]-]/ {
    s/^[[:space:]]*- "(ssh-(ed25519|rsa) [A-Za-z0-9+/=]+)( [^"]*)?"$/\1/p
}' \
    "$seed/user-data" > /run/conjet-authorized-keys
test -s /run/conjet-authorized-keys
chmod 0644 /run/conjet-authorized-keys
if [ ! -s /etc/ssh/ssh_host_ed25519_key ]; then
    ssh-keygen -q -t ed25519 -N '' -f /etc/ssh/ssh_host_ed25519_key
fi
/usr/sbin/sshd -f /dev/null -h /etc/ssh/ssh_host_ed25519_key \
    -o AllowUsers=conjet -o AuthorizedKeysFile=/run/conjet-authorized-keys \
    -o PermitRootLogin=no -o AuthenticationMethods=publickey -o PasswordAuthentication=no \
    -o KbdInteractiveAuthentication=no -o AllowAgentForwarding=no -o UseDNS=no
printf '%s\n' "$iid" > /run/lima-ssh-ready

# Lines contain a type and fixed fields. Mount destinations are base64
# encoded by the host so whitespace and quoting are never shell syntax.
set -- --exec-opt native.cgroupdriver=cgroupfs --shutdown-timeout 10 --log-level warn
while read -r kind arg mode dest; do
    case "$kind" in
        hybrid)
            printf '%s\n' "$arg" > /proc/sys/vm/percpu_pagelist_high_fraction
            echo 2 > /sys/module/page_reporting/parameters/page_reporting_order
            # Docker binds this binary inside each container. Alpine and
            # scratch images do not contain Ubuntu's dynamic loader.
            set -- "$@" --init --init-path /usr/bin/tini-static
            ;;
        tcg) ;;
        share)
            dir=$(printf '%s' "$dest" | base64 -d)
            case "$dir" in /*) ;; *) exit 1 ;; esac
            case "$mode" in ro|rw) ;; *) exit 1 ;; esac
            mkdir -p "$dir"
            mount -t 9p -o "trans=virtio,version=9p2000.L,msize=131072,nosuid,nodev,$mode" "$arg" "$dir"
            ;;
        *) exit 1 ;;
    esac
done < "$seed/provision.data/00000000"
ln -s /run/docker.sock /run/conjet-docker.sock
# The agent and dockerd are independent. Lima checks the per-boot ID and
# Conjet still waits for a real Docker API response on the forwarded socket.
(
    install -m 0755 "$seed/lima-guestagent" /run/lima-guestagent-bin
    printf '%s\n' "$iid" > /run/lima-boot-done
    exec /run/lima-guestagent-bin daemon --socket-owner=1000
) &
exec /usr/bin/dockerd "$@"

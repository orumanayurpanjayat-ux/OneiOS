// SPDX-License-Identifier: MIT
// Session-owned S25 Ultra cellular networking. Leave Android's addresses and
// connected routes installed. Only an exclusive, acknowledged add owns a delete.
#include "pdn_net.h"

#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <linux/fib_rules.h>
#include <net/if.h>
#include <poll.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <unistd.h>

#define PDN_RULE_PREF 30500u   // after Android's marked rules, before unreachable
#define PDN_FILE_LIMIT 65536

struct pdn_file {
    char *before;
    mode_t mode;
    bool changed;
    struct stat written;
};

struct link_state {
    unsigned index;
    bool up;
    uint32_t ip, mask;
    int mtu;
};

struct br_pdn_state {
    struct link_state original;
    uint32_t ip, mask;
    uint8_t prefix;
    int changed_mtu;
    bool raised, address_added, route_added, rule_added;
    // Wi-Fi was primary when the rule was added: the rule matches only
    // traffic bound to the PDN interface. Delete with the same selector.
    bool rule_oif;
    char *scratch;
    struct pdn_file uplink, resolv;
};

static void failure(const char *what) {
    fprintf(stderr, "pdn: %s failed (errno %d)\n", what, errno);
}

// Use the same kernel ABI on Linux and the Android NDK. One unicast socket
// per request, kernel-assigned port. Never infer ownership from EEXIST.
static int transact(struct nlmsghdr *h, size_t len, unsigned type, bool add, bool *owned) {
    int fd = socket(AF_NETLINK, SOCK_RAW | SOCK_CLOEXEC, NETLINK_ROUTE);
    if (fd < 0) return -1;
    struct sockaddr_nl kernel = { .nl_family = AF_NETLINK };
    *h = (struct nlmsghdr){
        .nlmsg_len = len, .nlmsg_type = type, .nlmsg_seq = 1,
        .nlmsg_flags = NLM_F_REQUEST | NLM_F_ACK | (add ? NLM_F_CREATE | NLM_F_EXCL : 0),
    };
    int err = 0;
    if (sendto(fd, h, len, 0, (struct sockaddr *)&kernel, sizeof kernel) < 0) {
        err = errno;
    } else {
        struct pollfd wait = { .fd = fd, .events = POLLIN };
        int n = poll(&wait, 1, 3000);
        if (n <= 0) err = n < 0 ? errno : ETIMEDOUT;
        else {
            struct { struct nlmsghdr h; struct nlmsgerr e; } ack;
            struct sockaddr_nl peer = { 0 };
            socklen_t size = sizeof peer;
            ssize_t got = recvfrom(fd, &ack, sizeof ack, MSG_DONTWAIT, (struct sockaddr *)&peer, &size);
            if (got < 0) err = errno;
            else if (got < (ssize_t)sizeof ack || ack.h.nlmsg_len < sizeof ack ||
                     size < sizeof peer || peer.nl_pid != 0 ||
                     ack.h.nlmsg_type != NLMSG_ERROR || ack.h.nlmsg_seq != h->nlmsg_seq ||
                     ack.e.msg.nlmsg_type != type) err = EPROTO;
            else err = -ack.e.error;
        }
    }
    close(fd);
    if (!err) {
        *owned = add;
        return 0;
    }
    if (add && err == EEXIST) return 0;
    if (!add && (err == ESRCH || err == ENOENT || err == EADDRNOTAVAIL)) return 0;
    errno = err;
    return -1;
}

struct attr32 { struct rtattr attr; uint32_t value; };

static int address(struct br_pdn_state *p, bool add) {
    struct {
        struct nlmsghdr h;
        struct ifaddrmsg a;
        struct attr32 local, flags;
    } msg = {
        .a = { .ifa_family = AF_INET, .ifa_index = p->original.index, .ifa_prefixlen = p->prefix },
        .local = { { RTA_LENGTH(4), IFA_LOCAL }, p->ip },
        .flags = { { RTA_LENGTH(4), IFA_FLAGS }, IFA_F_NOPREFIXROUTE },
    };
    return transact(&msg.h, sizeof msg, add ? RTM_NEWADDR : RTM_DELADDR, add, &p->address_added);
}

static int route(struct br_pdn_state *p, bool add) {
    struct {
        struct nlmsghdr h;
        struct rtmsg r;
        struct attr32 oif, src;
    } msg = {
        .r = { .rtm_family = AF_INET, .rtm_table = RT_TABLE_MAIN, .rtm_protocol = RTPROT_STATIC,
               .rtm_scope = RT_SCOPE_UNIVERSE, .rtm_type = RTN_UNICAST },
        .oif = { { RTA_LENGTH(4), RTA_OIF }, p->original.index },
        .src = { { RTA_LENGTH(4), RTA_PREFSRC }, p->ip },
    };
    return transact(&msg.h, sizeof msg, add ? RTM_NEWROUTE : RTM_DELROUTE, add, &p->route_added);
}

static int rule(struct br_pdn_state *p, bool add) {
    struct {
        struct nlmsghdr h;
        struct fib_rule_hdr r;
        struct attr32 priority;
        struct { struct rtattr attr; uint8_t protocol, pad[3]; } proto;
        struct { struct rtattr attr; char name[RTA_ALIGN(sizeof PDN_NETDEV)]; } oif;
    } msg = {
        .r = { .family = AF_INET, .table = RT_TABLE_MAIN, .action = FR_ACT_TO_TBL },
        .priority = { { RTA_LENGTH(4), FRA_PRIORITY }, PDN_RULE_PREF },
        .proto = { { RTA_LENGTH(1), FRA_PROTOCOL }, RTPROT_STATIC, { 0 } },
        .oif = { { RTA_LENGTH(sizeof PDN_NETDEV), FRA_OIFNAME }, PDN_NETDEV },
    };
    // Without the interface selector the rule sends all unmarked traffic to
    // the main table, whose default route is the PDN.
    size_t len = p->rule_oif ? sizeof msg : offsetof(__typeof__(msg), oif);
    return transact(&msg.h, len, add ? RTM_NEWRULE : RTM_DELRULE, add, &p->rule_added);
}

// True when uplink.state names a primary interface other than the PDN, as
// publish_uplink() reads it. A missing or unreadable file means no Wi-Fi.
static bool wifi_primary(const char *scratch) {
    char path[PATH_MAX];
    snprintf(path, sizeof path, "%s/uplink.state", scratch);
    int fd = open(path, O_RDONLY | O_CLOEXEC);
    if (fd < 0) return false;
    char *text = malloc(PDN_FILE_LIMIT + 1);
    ssize_t n = text ? read(fd, text, PDN_FILE_LIMIT) : -1;
    close(fd);
    bool wifi = false;
    if (n > 0) {
        text[n] = 0;
        for (const char *line = text; line && *line; ) {
            const char *end = strchr(line, '\n');
            if (!strncmp(line, "primary=", 8) && strncmp(line + 8, "rmnet_", 6)) wifi = true;
            line = end ? end + 1 : NULL;
        }
    }
    free(text);
    return wifi;
}

static int snapshot(int fd, struct link_state *link) {
    struct ifreq req = { .ifr_name = PDN_NETDEV };
    if (ioctl(fd, SIOCGIFINDEX, &req)) return -1;
    link->index = req.ifr_ifindex;
    if (ioctl(fd, SIOCGIFFLAGS, &req)) return -1;
    link->up = (req.ifr_flags & IFF_UP) != 0;
    if (ioctl(fd, SIOCGIFMTU, &req)) return -1;
    link->mtu = req.ifr_mtu;
    link->ip = link->mask = 0;
    if (ioctl(fd, SIOCGIFADDR, &req)) return errno == EADDRNOTAVAIL ? 0 : -1;
    link->ip = ((struct sockaddr_in *)&req.ifr_addr)->sin_addr.s_addr;
    if (ioctl(fd, SIOCGIFNETMASK, &req)) return -1;
    link->mask = ((struct sockaddr_in *)&req.ifr_netmask)->sin_addr.s_addr;
    return 0;
}

// Preserve all flags except the one bit this session changed.
static int set_up(int fd, bool up) {
    struct ifreq req = { .ifr_name = PDN_NETDEV };
    if (ioctl(fd, SIOCGIFFLAGS, &req)) return -1;
    if (up) req.ifr_flags |= IFF_UP;
    else req.ifr_flags &= (short)~IFF_UP;
    return ioctl(fd, SIOCSIFFLAGS, &req);
}

static int set_mtu(int fd, int mtu) {
    struct ifreq req = { .ifr_name = PDN_NETDEV, .ifr_mtu = mtu };
    return ioctl(fd, SIOCSIFMTU, &req);
}

static int configure_link(int fd, struct br_pdn_state *p, const qmi_wds_settings *s) {
    struct link_state *old = &p->original;
    if (snapshot(fd, old)) return -1;
    // An existing address on a down link can be a dormant Android bearer.
    // Never adopt it or repurpose an active link with a different address.
    if (old->ip && (!old->up || (s && (old->ip != p->ip || old->mask != p->mask)))) {
        errno = EADDRINUSE;
        return -1;
    }
    if (s && !old->ip) {
        if (address(p, true)) return -1;
        // Another networking client won the race since the snapshot.
        if (!p->address_added) { errno = EADDRINUSE; return -1; }
        if (s->mtu >= 576 && s->mtu <= 9000 && (int)s->mtu != old->mtu) {
            if (set_mtu(fd, s->mtu)) return -1;
            p->changed_mtu = s->mtu;
        }
    }
    if (!old->up) {
        if (set_up(fd, true)) return -1;
        p->raised = true;
    }
    return 0;
}

static void restore_link(int fd, struct br_pdn_state *p) {
    struct link_state now;
    if (snapshot(fd, &now)) { failure("read link for restore"); return; }
    if (now.index != p->original.index) return;
    if (p->route_added && route(p, false)) failure("remove route");
    // A newly assigned address, MTU or flags belong to the new link owner.
    if (now.ip && (now.ip != p->ip || now.mask != p->mask)) return;
    if (p->address_added && address(p, false)) failure("remove address");
    if (p->changed_mtu && now.mtu == p->changed_mtu && set_mtu(fd, p->original.mtu))
        failure("restore MTU");
    if (p->raised && now.up && set_up(fd, false)) failure("restore link flags");
}

// NetUplink can publish a newer Wi-Fi plan during the call. Do not overwrite
// or unlink its files when the bearer ends. An absent original has no backup.
static bool unchanged(const char *path, const struct stat *expected) {
    struct stat st;
    if (lstat(path, &st)) return !expected->st_mode && errno == ENOENT;
    return st.st_dev == expected->st_dev && st.st_ino == expected->st_ino &&
           st.st_size == expected->st_size && st.st_mtim.tv_sec == expected->st_mtim.tv_sec &&
           st.st_mtim.tv_nsec == expected->st_mtim.tv_nsec;
}

static int read_original(const char *path, struct pdn_file *file) {
    int fd = open(path, O_RDONLY | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK);
    if (fd < 0) return errno == ENOENT ? 0 : -1;
    struct stat *st = &file->written;
    int rc = -1;
    if (fstat(fd, st)) goto done;
    if (!S_ISREG(st->st_mode) || st->st_size < 0 || st->st_size > PDN_FILE_LIMIT) {
        errno = EINVAL;
        goto done;
    }
    size_t n = st->st_size;
    file->before = malloc(n + 1);
    if (!file->before) goto done;
    if (read(fd, file->before, n) != (ssize_t)n || memchr(file->before, 0, n)) {
        errno = EIO;
        goto done;
    }
    file->before[n] = 0;
    file->mode = st->st_mode & 0777;
    rc = 0;
done:
    close(fd);
    return rc;
}

static int publish(const char *path, const char *text, struct pdn_file *file) {
    char tmp[PATH_MAX];
    if (snprintf(tmp, sizeof tmp, "%s.pdn.XXXXXX", path) >= (int)sizeof tmp) {
        errno = ENAMETOOLONG;
        return -1;
    }
    int fd = mkstemp(tmp);
    if (fd < 0) return -1;
    size_t len = strlen(text);
    struct stat written;
    int rc = -1;
    if (fchmod(fd, file->before ? file->mode : 0644) || write(fd, text, len) != (ssize_t)len ||
        fstat(fd, &written)) goto done;
    if (!unchanged(path, &file->written)) { errno = EAGAIN; goto done; }
    if (rename(tmp, path)) goto done;
    file->written = written;
    file->changed = true;
    rc = 0;
done:
    close(fd);
    if (rc) unlink(tmp);
    return rc;
}

static void restore_file(const char *path, struct pdn_file *file) {
    if (file->changed && unchanged(path, &file->written)) {
        if (file->before ? publish(path, file->before, file) : unlink(path)) failure("restore uplink file");
    }
    free(file->before);
}

static bool valid_ip(const char *ip) {
    struct in_addr addr;
    return inet_pton(AF_INET, ip, &addr) == 1 && addr.s_addr && addr.s_addr != INADDR_BROADCAST;
}

static int publish_uplink(struct br_pdn_state *p, const qmi_wds_settings *s, const char *mask) {
    char path[PATH_MAX];
    snprintf(path, sizeof path, "%s/uplink.state", p->scratch);
    if (read_original(path, &p->uplink)) return -1;
    const char *orig = p->uplink.before ? p->uplink.before : "";
    // Preserve a Wi-Fi primary, its resolver and its DNS hints. Replace only
    // the cellular keys while Wi-Fi has priority.
    bool primary = true;
    for (const char *line = orig; line && *line; ) {
        const char *end = strchr(line, '\n');
        if (!strncmp(line, "primary=", 8) && strncmp(line + 8, "rmnet_", 6)) primary = false;
        line = end ? end + 1 : NULL;
    }
    // Reserve space for the bounded IPv4 fields and at most one missing
    // newline. Android's cross compiler does not always expose open_memstream.
    size_t cap = strlen(orig) + 512, used = 0;
    char *merged = malloc(cap);
    if (!merged) return -1;
    for (const char *line = orig; line && *line; ) {
        const char *end = strchr(line, '\n');
        size_t len = end ? (size_t)(end - line) : strlen(line);
        if (strncmp(line, "cell_", 5) && (!primary || (strncmp(line, "primary=", 8) &&
            strncmp(line, "dns1=", 5) && strncmp(line, "dns2=", 5)))) {
            memcpy(merged + used, line, len);
            used += len;
            merged[used++] = '\n';
        }
        line = end ? end + 1 : NULL;
    }
    int n = snprintf(merged + used, cap - used, "cell_ifname=%s\ncell_ip=%s\ncell_mask=%s\ncell_prefix=%u\ncell_mtu=%d\ncell_gateway=%s\n",
            PDN_NETDEV, s->ipv4, mask, p->prefix, p->changed_mtu ? p->changed_mtu : p->original.mtu,
            valid_ip(s->gateway) ? s->gateway : s->ipv4);
    if (n < 0 || (size_t)n >= cap - used) goto overflow;
    used += n;
    char resolv[160] = "# OneiOS cellular PDN\n";
    if (primary) {
        n = snprintf(merged + used, cap - used, "primary=%s\n", PDN_NETDEV);
        if (n < 0 || (size_t)n >= cap - used) goto overflow;
        used += n;
        const char *dns[] = { s->dns1, s->dns2 };
        int count = 0;
        for (unsigned i = 0; i < 2; i++) {
            if (!valid_ip(dns[i])) continue;
            n = snprintf(merged + used, cap - used, "dns%d=%s\n", ++count, dns[i]);
            if (n < 0 || (size_t)n >= cap - used) goto overflow;
            used += n;
            size_t len = strlen(resolv);
            snprintf(resolv + len, sizeof resolv - len, "nameserver %s\n", dns[i]);
        }
    }
    int rc = publish(path, merged, &p->uplink);
    free(merged);
    if (rc || !primary) return rc;
    snprintf(path, sizeof path, "%s/resolv.conf", p->scratch);
    if (read_original(path, &p->resolv)) return -1;
    return publish(path, resolv, &p->resolv);
overflow:
    free(merged);
    errno = EOVERFLOW;
    return -1;
}

void br_pdn_net_restore(struct br_pdn_net *net) {
    struct br_pdn_state *p = net->state;
    if (!p) return;
    net->state = NULL;
    if (p->scratch) {
        char path[PATH_MAX];
        snprintf(path, sizeof path, "%s/resolv.conf", p->scratch);
        restore_file(path, &p->resolv);
        snprintf(path, sizeof path, "%s/uplink.state", p->scratch);
        restore_file(path, &p->uplink);
        free(p->scratch);
    }
    // The policy rule outlives a removed rmnet interface, so undo it even
    // when the original device is gone.
    if (p->rule_added && rule(p, false)) failure("remove policy rule");
    if (p->raised || p->changed_mtu || p->address_added || p->route_added) {
        int fd = socket(AF_INET, SOCK_DGRAM | SOCK_CLOEXEC, 0);
        if (fd < 0) failure("open link for restore");
        else { restore_link(fd, p); close(fd); }
    }
    free(p);
}

static int apply(struct br_pdn_net *net, const qmi_wds_settings *s, const char *scratch) {
    if (net->state) { errno = EALREADY; return -1; }
    struct br_pdn_state *p = calloc(1, sizeof *p);
    if (!p) return -1;
    net->state = p;
    const char *mask = s && s->mask[0] ? s->mask : "255.255.255.255";
    if (s) {
        struct in_addr addr;
        if (!s->have_ipv4 || !valid_ip(s->ipv4) || inet_pton(AF_INET, mask, &addr) != 1 ||
            !scratch || !*scratch || strlen(scratch) + 32 >= PATH_MAX) {
            errno = EINVAL;
            goto failed;
        }
        uint32_t bits = ntohl(addr.s_addr);
        if (!bits || (~bits & (~bits + 1))) { errno = EINVAL; goto failed; }
        p->mask = addr.s_addr;
        p->prefix = __builtin_popcount(bits);
        inet_pton(AF_INET, s->ipv4, &p->ip);
        p->scratch = strdup(scratch);
        if (!p->scratch) goto failed;
    }
    int fd = socket(AF_INET, SOCK_DGRAM | SOCK_CLOEXEC, 0);
    if (fd < 0) goto failed;
    int rc = configure_link(fd, p, s);
    close(fd);
    if (rc) goto failed;
    if (s) {
        p->rule_oif = wifi_primary(scratch);
        if (p->rule_oif) fprintf(stderr, "pdn: Wi-Fi is primary, policy rule limited to %s\n", PDN_NETDEV);
        if (route(p, true) || rule(p, true) || publish_uplink(p, s, mask)) goto failed;
    }
    return 0;
failed:
    {
        int err = errno;
        br_pdn_net_restore(net);
        errno = err;
        return -1;
    }
}

int br_pdn_net_apply(struct br_pdn_net *net, const qmi_wds_settings *s, const char *scratch) {
    if (!s) { errno = EINVAL; return -1; }
    return apply(net, s, scratch);
}

int br_pdn_net_guest_up(struct br_pdn_net *net) {
    return apply(net, NULL, NULL);
}

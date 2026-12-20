# SPDX-License-Identifier: BSD-2-Clause
"""Resolve saved queue rules and compare them to read-only IPFW and dummynet listings."""

from ipaddress import IPv4Address, IPv4Network
import re

from modules.addons.template_helpers import Helpers


DIRECTIONS = ('download', 'upload')


class Rejected(Exception):
    """Only fixed reason codes may cross the configd boundary."""


def require(condition, reason='invalid_binding'):
    if not condition:
        raise Rejected(reason)


def number(value, maximum=65535):
    require(isinstance(value, str) and re.fullmatch(r'[1-9][0-9]{0,9}', value)
            and int(value) <= maximum, 'invalid_number')
    return int(value)


def device(data, name):
    entry = data['interfaces'][name]
    require(entry.get('enable') == '1' and re.fullmatch(r'[A-Za-z][A-Za-z0-9_.-]{0,14}', entry['if'])
            and entry['if'] != 'none', 'invalid_interface')
    return entry['if']


def resolve(data):
    """Match the core templates, including sorted rule offsets and interface2 reversal."""
    helpers = Helpers(data)
    settings = data['OPNsense']['Unravel']
    fields = {'@version', '@persisted_at', '@description', 'enabled', 'boot', 'control', 'interface', 'law', 'protocol', 'reflectors'}
    for direction in DIRECTIONS:
        fields.update(direction + suffix for suffix in ('_rule', '_scheduler', '_base', '_min', '_max'))
    require(settings.keys() <= fields, 'invalid_settings')
    settings = {key: value for key, value in settings.items() if not key.startswith('@')}
    require(settings.get('control', '0') in ('0', '1'), 'invalid_settings')
    require(settings.get('boot', '0') in ('0', '1'), 'invalid_settings')
    control = settings.get('control') == '1'
    wan = settings['interface']
    interface = device(data, wan)
    require(settings['protocol'] in ('icmp-echo', 'icmp-timestamps', 'irtt')
            and settings['law'] in ('sqma', 'cake'), 'invalid_settings')
    hosts = settings['reflectors'].split(',')
    require(3 <= len(hosts) <= 6 and len(set(hosts)) == len(hosts), 'invalid_reflectors')
    for host in hosts:
        ip = IPv4Address(host)
        require(0 < ip.packed[0] < 224 and not (ip.is_loopback or ip.is_link_local), 'invalid_reflectors')

    rules = helpers.toList('OPNsense.TrafficShaper.rules.rule', 'sequence', 'int')
    queues = helpers.toList('OPNsense.TrafficShaper.queues.queue')
    pipes = helpers.toList('OPNsense.TrafficShaper.pipes.pipe')
    overrides = helpers.toList('OPNsense.Cake.pipes.pipe')

    def lookup(uuid, tag, entries):
        require(re.fullmatch(r'[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}', uuid)
                and helpers.getUUIDtag(uuid) == tag)
        node = helpers.getUUID(uuid)
        require(node.get('enabled') == '1'
                and [entry for entry in entries if entry['@uuid'] == uuid] == [node])
        if tag != 'rule':
            require(sum(number(entry['number']) == number(node['number']) for entry in entries) == 1)
        return node

    targets = {}
    for direction in DIRECTIONS:
        uuid = settings.get(direction + '_rule')
        if not uuid:
            continue
        rule = lookup(uuid, 'rule', rules)
        queue = lookup(rule['target'], 'queue', queues)
        pipe = lookup(queue['pipe'], 'pipe', pipes)
        expected = settings[direction + '_scheduler']
        require(expected in ('fq_codel', 'cake') and pipe['scheduler'] == 'fq_codel'
                and pipe.get('mask') == 'none' and not pipe.get('delay'), 'unsupported_pipe')
        require(queue['mask'] in ('none', 'src-ip', 'dst-ip'), 'unsupported_mask')
        require(all(item == queue or item['pipe'] != pipe['@uuid'] for item in queues), 'shared_pipe')
        require(all(item == rule or item.get('enabled') != '1'
                    or item.get('target') not in (rule['target'], queue['pipe']) for item in rules), 'shared_pipe')
        require(all(item['pipe'] != int(pipe['number']) for item in targets.values()), 'shared_pipe')
        require(rule['proto'] in ('ip', 'ip4')
                and all(rule[k] == 'any' for k in ('source', 'destination', 'src_port', 'dst_port'))
                and not any(rule.get(k) for k in ('iplen', 'dscp'))
                and all(rule.get(k, '0') == '0' for k in ('source_not', 'destination_not')), 'unsupported_rule')
        first, second = rule['interface'], rule.get('interface2')
        require((first == wan) != (second == wan) and rule['direction'] in ('in', 'out'))
        incoming = rule['direction'] == ('in' if first == wan else 'out')
        require(incoming == (direction == 'download'))
        if second:
            recv, xmit = device(data, first), device(data, second)
            require(recv != xmit)
            if rule['direction'] == 'out':
                recv, xmit = xmit, recv
            match = [('recv', recv), ('xmit', xmit)]
        else:
            match = [(rule['direction'], ''), ('via', interface)]
        base = number(settings[direction + '_base'], 4294967)
        minimum = number(settings[direction + '_min'], 100)
        maximum = number(settings[direction + '_max'], 1000)
        require(base * minimum >= 100 and maximum >= 100 and base * maximum <= 429496700, 'invalid_rates')
        cake = [item for item in overrides if item.get('enabled') == '1' and item['pipe'] == pipe['@uuid']]
        require(len(cake) <= 1, 'ambiguous_override')
        targets[direction] = dict(pipe=int(pipe['number']), queue=int(queue['number']), expected=expected,
                                  rule=rule, rule_number=60001 + rules.index(rule), match=match,
                                  queue_config=queue, pipe_config=pipe, cake=cake[0] if cake else None)
    require(targets, 'missing_direction')
    if control:
        require(len(targets) == 2 and all(t['expected'] == 'cake' and t['cake'] for t in targets.values()),
                'control_requires_cake_pair')
    return dict(mode='control' if control else 'monitor', settings=settings, interface=interface, hosts=hosts, targets=targets)


def reflector_routes(table, plan):
    """An isolated FIB may have only explicit routes. Never infer absence from a failed lookup."""
    rows = [line.split() for line in table.splitlines() if line.strip()]
    require(table.endswith('\n') and len(rows) > 3
            and rows[0] in (['Routing', 'tables'], ['Routing', 'tables', '(fib:', '0)'])
            and rows[1] == ['Internet:']
            and rows[2] == ['Destination', 'Gateway', 'Flags', 'Netif', 'Expire'], 'route_unknown')
    routes = {}
    try:
        for row in rows[3:]:
            require(len(row) == 4 or (len(row) == 5 and row[4].isdigit()), 'route_unknown')
            destination, gateway, flags, interface = row[:4]
            network = IPv4Network('0.0.0.0/0' if destination == 'default' else destination)
            if not re.fullmatch(r'link#[0-9]+', gateway):
                IPv4Address(gateway)
            require(re.fullmatch(r'[A-Za-z123]+', flags) and re.fullmatch(r'[\w.-]+', interface),
                    'route_unknown')
            routes.setdefault(network, []).append((interface, flags, gateway))
    except ValueError as exc:
        raise Rejected('route_unknown') from exc

    default = IPv4Network('0.0.0.0/0')
    selected = {'default': default} if default in routes else {}
    for host in plan['hosts']:
        address = IPv4Address(host)
        matches = [network for network in routes if address in network]
        require(matches, 'route_missing')
        selected[host] = max(matches, key=lambda network: network.prefixlen)
    gateways = {}
    for host, network in selected.items():
        require(len(routes[network]) == 1, 'route_ambiguous')
        interface, flags, gateway = routes[network][0]
        require(interface == plan['interface'], 'route_mismatch')
        require('U' in flags and not set(flags).intersection('RBb'), 'route_rejected')
        gateways[host] = gateway
    return gateways


def check_route(route, host, gateway, interface):
    def values(key):
        return re.findall(r'^[ \t]*' + key + r':[ \t]*(\S+)[ \t]*$', route, re.M)

    targets = ('default', '0.0.0.0') if host == 'default' else (host,)
    require(len(values('route to')) == 1 and values('route to')[0] in targets
            and values('fib') in ([], ['0']), 'route_unknown')
    require(values('interface') == [interface], 'route_mismatch')
    if not gateway.startswith('link#'):
        require(values('gateway') == [gateway], 'route_mismatch')
    flags = values('flags')
    require(len(flags) == 1 and re.fullmatch(r'<[A-Z0-9_,]+>', flags[0]), 'route_unknown')
    flags = set(flags[0][1:-1].split(','))
    require('UP' in flags and not flags.intersection(('REJECT', 'BLACKHOLE', 'BROADCAST')), 'route_rejected')


def check_rule(target, lines):
    hits = []
    for line in lines:
        body, _, comment = line.partition('//')
        fields = body.split()
        if len(fields) < 5 or fields[3] not in ('pipe', 'queue'):
            continue
        if fields[3] == 'pipe':
            require(fields[4] != str(target['pipe']), 'shared_pipe')
        if fields[3] == 'queue' and fields[4] == str(target['queue']):
            hits.append((fields, comment.split()))
    require(len(hits) == 1, 'rule_mismatch')
    fields, comment = hits[0]
    rule = target['rule']
    require(comment and comment[0] == rule['@uuid'] and int(fields[0]) == target['rule_number']
            and fields[5:10] == [rule['proto'], 'from', 'any', 'to', 'any'], 'rule_mismatch')
    # ipfw can display the interface tests in either order.
    match = target['match']
    forward = ' '.join(' '.join(pair).strip() for pair in match)
    reverse = ' '.join(' '.join(pair).strip() for pair in reversed(match))
    require(' '.join(fields[10:]) in (forward, reverse), 'rule_mismatch')
    return {'packets': int(fields[1]), 'bytes': int(fields[2])}

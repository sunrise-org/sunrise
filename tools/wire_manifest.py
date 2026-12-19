#!/usr/bin/env python3
"""One manifest-backed capture validator for tools/test_wire_stream_parity.py and tools/wire_replay.py.

A harness run writes manifest.json beside its captures: the clients, the scenarios in order with their measured
window lengths, the options both clients started with, and which phases ran (required resource pack, transfer,
Grim, TPS, phase). Live runs and --compare-only go through validate() with that manifest, so saved captures
cannot skip a check because an environment variable is missing now, and a truncated, errored, unmarked or
misordered capture is refused before any comparison can call it a match.
"""
import json
from pathlib import Path

from tools import net_capture, wire_stream

VERSION = 1
MANIFEST = 'manifest.json'
RESOURCE_PACK_PACKETS = ('resource_pack_push', 'resource_pack_pop', 'resource_pack')


class ManifestError(Exception):
    pass


def validate_schema(manifest):
    if not isinstance(manifest, dict) or manifest.get('version') != VERSION:
        raise ManifestError(f'the capture manifest is not version {VERSION}')
    if manifest.get('mode') not in ('live', 'replay'):
        raise ManifestError(f"the capture manifest's mode is {manifest.get('mode')!r}, not live or replay")
    clients = manifest.get('clients')
    if not isinstance(clients, list) or not clients or not all(isinstance(c, str) for c in clients) \
            or len(set(clients)) != len(clients):
        raise ManifestError(f'the capture manifest names clients {clients!r}')
    scenarios = manifest.get('scenarios')
    if not isinstance(scenarios, list) or not scenarios or not all(isinstance(s, str) and s for s in scenarios) \
            or len(set(scenarios)) != len(scenarios):
        raise ManifestError(f'the capture manifest names scenarios {scenarios!r}')
    ticks = manifest.get('ticks')
    if not isinstance(ticks, dict) or set(ticks) != set(scenarios) or not all(
            isinstance(v, int) and v >= 0 for v in ticks.values()):
        raise ManifestError('the capture manifest has no measured window length for each scenario')
    flags = manifest.get('flags')
    if not isinstance(flags, dict):
        raise ManifestError('the capture manifest has no flags')
    for key in ('resource_pack', 'transfer', 'grim'):
        if not isinstance(flags.get(key), bool):
            raise ManifestError(f'the capture manifest flag {key} is not a boolean')
    if not isinstance(flags.get('transfer_ticks'), int) or flags['transfer_ticks'] < 0:
        raise ManifestError('the capture manifest transfer_ticks is not a non-negative integer')
    if flags.get('phase') is not None and not isinstance(flags['phase'], (int, float)):
        raise ManifestError('the capture manifest phase is not a number or null')
    if flags.get('server_tps') is not None and not isinstance(flags['server_tps'], str):
        raise ManifestError('the capture manifest server_tps is not a string or null')
    options = flags.get('options')
    if not isinstance(options, dict) or not all(isinstance(k, str) and isinstance(v, str)
                                                for k, v in options.items()):
        raise ManifestError('the capture manifest options are not a string mapping')


def write(out, manifest):
    validate_schema(manifest)
    (Path(out) / MANIFEST).write_text(json.dumps(manifest, indent=1) + '\n')


def load(out):
    path = Path(out) / MANIFEST
    try:
        data = json.loads(path.read_text())
    except OSError as e:
        raise ManifestError(f'{path}: {e}')
    except ValueError as e:
        raise ManifestError(f'{path}: invalid JSON: {e}')
    validate_schema(data)
    return data


def load_rows(path):
    path = Path(path)
    rows = []
    try:
        text = path.read_text(encoding='utf-8')
    except OSError as e:
        raise ManifestError(f'{path}: {e}')
    except UnicodeDecodeError as e:
        raise ManifestError(f'{path}: not UTF-8: {e}')
    if text and not text.endswith('\n'):
        raise ManifestError(f'{path}: the capture ends in a truncated line')
    for number, line in enumerate(text.splitlines(), 1):
        try:
            row = json.loads(line)
        except ValueError as e:
            raise ManifestError(f'{path}:{number}: invalid JSON: {e}')
        if not isinstance(row, dict):
            raise ManifestError(f'{path}:{number}: not a capture row')
        rows.append(row)
    return rows


def resource_pack_exchange(rows):
    """The ordered configuration resource-pack exchange of connection 1, from captured rows: (direction,
    packet, uuid, action). `resource_pack_push`'s UUID is its first 16 bytes; `resource_pack_pop` carries an
    optional UUID after its presence byte; a client `resource_pack` answer carries a UUID then an action varint
    (3 accepted, 4 downloaded, 0 successfully loaded). Missing or undecodable fields are None."""
    exchange = []
    for e in rows:
        if e.get('conn') != 1 or e.get('state') != 'configuration' or e.get('name') not in RESOURCE_PACK_PACKETS:
            continue
        name, direction = e['name'], e.get('dir')
        body = bytes.fromhex(e.get('data', '')) if 'data' in e else b''
        if name == 'resource_pack_push':
            uuid, action = (body[:16].hex() if len(body) >= 16 else None), None
        elif name == 'resource_pack_pop':
            if body == b'\x00':
                uuid = None
            elif len(body) == 17 and body[0]:
                uuid = body[1:].hex()
            else:
                raise ManifestError('a resource-pack removal has an invalid optional UUID')
            action = None
        else:
            uuid = body[:16].hex() if len(body) >= 16 else None
            try:
                action = net_capture.read_varint(body, 16)[0] if direction == 'c2s' and len(body) > 16 else None
            except (IndexError, ValueError):
                action = None
        exchange.append((direction, name, uuid, action))
    return exchange


def check_resource_pack_exchange(exchange, who):
    """One client's ordered pack exchange: each offered UUID is answered Accepted (3), Downloaded (4), then
    Successfully Loaded (0) in order, only after its push; pops name an offered pack already loaded."""
    if not exchange:
        raise ManifestError(f'{who}: no required resource-pack configuration exchange was captured')
    stage = {}
    offered = False
    for index, (direction, name, uuid, action) in enumerate(exchange):
        where = f'{who} exchange #{index} {direction} {name} {uuid} {action}'
        if direction == 's2c' and name == 'resource_pack_push':
            if uuid is None:
                raise ManifestError(f'{where}: push has no UUID')
            if uuid in stage:
                raise ManifestError(f'{where}: duplicate push of {uuid}')
            stage[uuid] = 0
            offered = True
        elif direction == 's2c' and name == 'resource_pack_pop':
            if uuid is None:
                if any(v != 3 for v in stage.values()):
                    raise ManifestError(f'{where}: pop before every offered pack loaded')
                stage.clear()
            else:
                if uuid not in stage:
                    raise ManifestError(f'{where}: pop of a pack not offered')
                if stage[uuid] != 3:
                    raise ManifestError(f'{where}: pop before {uuid} loaded')
                del stage[uuid]
        elif direction == 'c2s' and name == 'resource_pack':
            if uuid is None or uuid not in stage:
                raise ManifestError(f'{where}: answer for a pack not offered')
            expected = {0: 3, 1: 4, 2: 0}.get(stage[uuid])
            if expected is None or action is None or int(action) != expected:
                raise ManifestError(f'{where}: expected action {expected}, got {action}')
            stage[uuid] += 1
        else:
            raise ManifestError(f'{where}: not a resource-pack configuration exchange packet')
    if not offered:
        raise ManifestError(f'{who}: the server offered no required resource pack')
    missing = [uuid for uuid, progress in stage.items() if progress != 3]
    if missing:
        raise ManifestError(f'{who}: required resource pack not loaded: {missing}')


def check_resource_pack(exchanges, names):
    """Both clients' exchanges equal, each a complete ordered per-UUID Accepted -> Downloaded -> Loaded run."""
    first, second = list(exchanges.values())
    if first != second:
        first_name, second_name = names
        raise ManifestError(f'the resource-pack configuration exchange differs: {first_name} {first}, '
                            f'{second_name} {second}')
    for who, exchange in zip(names, (first, second)):
        check_resource_pack_exchange(exchange, who)


def validate_transfer(rows, path, who, required_ticks):
    conn2 = [r for r in rows if r.get('conn') == 2 and 'name' in r]
    if not conn2:
        raise ManifestError(f'{path}: {who} made no second connection after the transfer')
    handshake = next((r for r in conn2 if r.get('dir') == 'c2s'
                      and r.get('state') == 'handshake' and r.get('name') == 'intention'), None)
    if handshake is None:
        raise ManifestError(f'{path}: {who} sent no handshake on the second connection')
    try:
        reader = wire_stream.Reader(bytes.fromhex(handshake['data']))
        reader.varint()
        reader.string()
        reader.short()
        intent = reader.varint()
    except (KeyError, ValueError, IndexError) as error:
        raise ManifestError(f'{path}: {who} sent a malformed second handshake') from error
    if intent != 3:
        raise ManifestError(f'{path}: {who} opened its second connection with intent {intent}, expected transfer')
    ticks = sum(r.get('dir') == 'c2s' and r.get('state') == 'play' and r.get('name') == 'client_tick_end'
                for r in conn2)
    if ticks < required_ticks:
        raise ManifestError(f'{path}: {who} transferred {ticks} play ticks, expected {required_ticks}: '
                            'the capture is short')


def reject_errors(rows, path):
    for row in rows:
        if row.get('event') == 'error':
            raise ManifestError(f"{path}: proxy recorded an error (conn {row.get('conn')}, {row.get('dir')}): "
                                f"{row.get('error')}")
        if row.get('event') == 'capture_end' and row.get('incomplete'):
            raise ManifestError(f'{path}: capture ended incomplete: {row["incomplete"]}')


def validate_capture(manifest, who, capture):
    path = Path(capture)
    rows = load_rows(path)
    reject_errors(rows, path)
    packets = [r for r in rows if r.get('event') != 'capture_end']
    first_connection = [r for r in packets if r.get('conn') == 1]
    expected = manifest['scenarios']
    marks = wire_stream.mark_ids(first_connection)
    if marks != expected:
        raise ManifestError(f'{path}: scenario marks {marks}, expected {expected}')
    runs = wire_stream.scenarios(first_connection, exact=manifest['mode'] == 'replay')
    if len(runs) != len(manifest['scenarios']):
        raise ManifestError(f'{path}: {len(runs)} marked scenarios, expected {len(manifest["scenarios"])}')
    for name, run in zip(manifest['scenarios'], runs):
        ticks = manifest['ticks'][name]
        if not wire_stream.complete(run, ticks):
            raise ManifestError(f'{path}: scenario {name} ended {max(len(run) - 1, 0)} ticks into the '
                                f'{ticks + 1}-tick measured window: the capture is short')
    flags = manifest['flags']
    if flags['transfer']:
        validate_transfer(packets, path, who, flags['transfer_ticks'])
    if flags['resource_pack']:
        exchange = resource_pack_exchange(packets)
        try:
            check_resource_pack_exchange(exchange, who)
        except ManifestError as e:
            raise ManifestError(f'{path}: {e}')
    return packets


def validate(manifest, captures):
    """Validate both captures against their manifest; returns the loaded rows by client."""
    validate_schema(manifest)
    if set(captures) != set(manifest['clients']):
        raise ManifestError(f'the captures name {sorted(captures)}, the manifest {manifest["clients"]}')
    packets = {}
    for who in manifest['clients']:
        packets[who] = validate_capture(manifest, who, captures[who])
    if manifest['flags']['resource_pack']:
        try:
            check_resource_pack({who: resource_pack_exchange(packets[who]) for who in manifest['clients']},
                                manifest['clients'])
        except ManifestError as e:
            raise ManifestError(f'resource pack: {e}')
    return packets

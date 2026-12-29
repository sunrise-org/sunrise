"""The 26.4 login order in tools/login_options.py and in everything that uses it: the bare clients and the proxy."""
import io
import json
import socket
import threading
import unittest
from unittest import mock

from tools import datafix_worlds, join_probe, login_options, net_capture, vanilla_login

frame = join_probe.frame
SETUP_16 = b'\x03\x10'
LARGE = bytes(300)


def login_finished(options):
    return b'\x02' + bytes(33) + bytes([options])


class LoginOptionsTests(unittest.TestCase):
    def test_the_flag_turns_the_staged_threshold_on_only_after_the_answer(self):
        # -1 as a signed and as an unsigned VarInt reader returns it; None: no setup_compression.
        for staged, options, want in ((64, 2, 64), (0, 2, 0), (-1, 2, 0), (0xFFFFFFFF, 2, 0), (None, 2, 0), (64, 0, -1)):
            with self.subTest(staged=staged, options=options):
                login = login_options.LoginOptions()
                if staged is not None:
                    login.stage_compression(staged)
                self.assertEqual(login.answered(-1), -1)
                login.announce(login_finished(options)[1:])
                self.assertEqual(login.answered(-1), want)

    def test_encryption_and_a_missing_options_byte_are_refused(self):
        for payload, reason in ((b'\x01', 'encryption'), (b'\x03', 'encryption'), (b'', 'options byte')):
            with self.subTest(payload=payload), self.assertRaisesRegex(ValueError, reason):
                login_options.LoginOptions().announce(payload)


class ClientTests(unittest.TestCase):
    """The bare clients against a scripted server that checks how every frame is framed."""

    def serve(self, script):
        listener = socket.socket()
        self.addCleanup(listener.close)
        listener.bind(('127.0.0.1', 0))
        listener.listen(1)
        listener.settimeout(5)
        failures = []

        def run():
            try:
                peer, _ = listener.accept()
                with peer:
                    peer.settimeout(5)
                    script(peer, peer.makefile('rb'))
            except BaseException as error:
                failures.append(error)
        thread = threading.Thread(target=run, daemon=True)
        thread.start()

        def finish():
            thread.join(10)
            self.assertFalse(thread.is_alive())
            self.assertEqual(failures, [])
        return listener.getsockname()[1], finish

    def expect(self, reader, raw):
        self.assertEqual(reader.read(len(raw)), raw)

    def read_plain(self, reader, packet_id):
        length = reader.read(1)[0]
        self.assertEqual(reader.read(length)[0], packet_id)

    def configure(self, peer, reader, threshold, known_packs):
        # A large frame each way shows which threshold is on; the pong echoes the ping's payload.
        peer.sendall(frame(threshold, bytes([known_packs])))
        self.expect(reader, frame(threshold, b'\x07\x00'))
        peer.sendall(frame(threshold, b'\x05' + LARGE))
        self.expect(reader, frame(threshold, b'\x05' + LARGE))
        peer.sendall(frame(threshold, b'\x03'))
        self.expect(reader, frame(threshold, b'\x03'))

    def staged_login(self, options, threshold):
        def script(peer, reader):
            self.read_plain(reader, 0)
            self.read_plain(reader, 0)
            peer.sendall(frame(-1, SETUP_16) + frame(-1, login_finished(options)))
            self.expect(reader, b'\x01\x03')   # login_acknowledged, uncompressed
            self.configure(peer, reader, threshold, 15)
        return self.serve(script)

    def test_vanilla_login_acknowledges_uncompressed_then_follows_the_flag(self):
        for options, threshold in ((2, 16), (0, -1)):
            with self.subTest(options=options):
                port, finish = self.staged_login(options, threshold)
                with mock.patch.object(vanilla_login.lab, 'version_info', return_value={'protocol_version': 778}):
                    vanilla_login.join('127.0.0.1', port, 'Tester', 0)
                finish()

    def test_datafix_bot_of_26_4_acknowledges_uncompressed_then_follows_the_flag(self):
        for options, threshold in ((2, 16), (0, -1)):
            with self.subTest(options=options):
                port, finish = self.staged_login(options, threshold)
                bot = datafix_worlds.Bot(port, 778, 'Tester')
                self.addCleanup(bot.sock.close)
                self.addCleanup(bot.stop.set)
                finish()

    def test_datafix_bot_of_an_older_version_compresses_right_after_setup_compression(self):
        def script(peer, reader):
            self.read_plain(reader, 0)
            self.read_plain(reader, 0)
            peer.sendall(frame(-1, SETUP_16) + frame(16, b'\x02' + bytes(33)))
            self.expect(reader, frame(16, b'\x03'))
            self.configure(peer, reader, 16, 15)
        port, finish = self.serve(script)
        bot = datafix_worlds.Bot(port, 777, 'Tester')
        self.addCleanup(bot.sock.close)
        self.addCleanup(bot.stop.set)
        finish()


class ProxyTests(unittest.TestCase):
    """The same login through the live pipes and the sealed recorder."""

    def live(self, exchanges):
        out = io.StringIO()
        client, proxy_client = socket.socketpair()
        proxy_server, server = socket.socketpair()
        for sock in (client, server):
            self.addCleanup(sock.close)
            sock.settimeout(5)
        session = net_capture.Session(1, out, net_capture.load_names(), threading.Lock(), True,
                                      sockets=(proxy_client, proxy_server))
        session.state = dict.fromkeys(('clientbound', 'serverbound'), 'login')
        pipes = (net_capture.Pipe(session, 'serverbound', proxy_client, proxy_server),
                 net_capture.Pipe(session, 'clientbound', proxy_server, proxy_client))
        for pipe in pipes:
            pipe.start()
        forwarded = []
        for direction, raw in exchanges:
            source, target = (client, server) if direction == 'serverbound' else (server, client)
            source.sendall(raw)
            with target.makefile('rb') as reader:
                forwarded.append(reader.read(len(raw)) == raw)
        client.close()
        for pipe in pipes:
            pipe.join(5)
            self.assertFalse(pipe.is_alive())
        rows = [json.loads(line) for line in out.getvalue().splitlines()]
        return rows, [row['error'] for row in rows if row.get('event') == 'error'], forwarded

    def sealed(self, exchanges):
        out = io.StringIO()
        recorder = net_capture.SealedWriter(out, True)
        session = net_capture.SealedSession(1, net_capture.load_names(), (), recorder)
        session.state = dict.fromkeys(('clientbound', 'serverbound'), 'login')
        for ticket, (direction, raw) in enumerate(exchanges):
            recorder.offer(session, ticket, 0, direction, raw)
        incomplete = recorder.finish()
        return [json.loads(line) for line in out.getvalue().splitlines()], list(incomplete.values()), None

    def test_both_directions_switch_after_the_uncompressed_acknowledgement(self):
        for path in (self.live, self.sealed):
            for options, threshold in ((2, 16), (0, -1)):
                with self.subTest(path=path.__name__, options=options):
                    rows, errors, _ = path([
                        ('clientbound', frame(-1, SETUP_16)),
                        ('clientbound', frame(-1, login_finished(options))),
                        ('serverbound', b'\x01\x03'),
                        ('serverbound', frame(threshold, b'\x00' + LARGE)),
                        ('clientbound', frame(threshold, b'\x01' + LARGE)),
                    ])
                    self.assertEqual(errors, [])
                    self.assertEqual([(row['state'], row['name'], row['size']) for row in rows], [
                        ('login', 'setup_compression', 1), ('login', 'login_finished', 34),
                        ('login', 'login_acknowledged', 0),
                        ('configuration', 'client_information', 300), ('configuration', 'custom_payload', 300)])

    def test_apply_options_switches_compression_after_options_applied(self):
        for path in (self.live, self.sealed):
            with self.subTest(path=path.__name__):
                rows, errors, _ = path([
                    ('clientbound', frame(-1, SETUP_16)),
                    ('clientbound', frame(-1, b'\x06\x02')),
                    ('serverbound', b'\x01\x05'),
                    ('clientbound', frame(16, login_finished(0))),
                    ('serverbound', frame(16, b'\x03')),
                ])
                self.assertEqual(errors, [])
                self.assertEqual([row['name'] for row in rows], ['setup_compression', 'apply_options', 'options_applied',
                                                                 'login_finished', 'login_acknowledged'])

    def test_encryption_ends_the_capture_with_a_clear_error(self):
        for path in (self.live, self.sealed):
            with self.subTest(path=path.__name__):
                _, errors, forwarded = path([('clientbound', frame(-1, b'\x06\x01'))])
                self.assertEqual(len(errors), 1)
                self.assertIn('the server turns encryption on', errors[0])
                self.assertIn(forwarded, (None, [False]))


if __name__ == '__main__':
    unittest.main()

"""No hypervisor, guest files or network required."""
import json
import socket
import time
import unittest

from tools.vm_branch import Channel, Monitor, branch, compare


class BranchProtocol(unittest.TestCase):
    def channel(self, payload):
        host, guest = socket.socketpair()
        self.addCleanup(host.close)
        self.addCleanup(guest.close)
        guest.sendall(payload)
        guest.shutdown(socket.SHUT_WR)
        return Channel(host, time.monotonic() + 2)

    def test_exact_line_not_substring(self):
        console = self.channel(b'NOT READY\nREADY\r\nnext\n')
        self.assertEqual(console.through(b'READY'), [b'NOT READY'])
        self.assertEqual(console.line(), b'next')
        with self.assertRaisesRegex(RuntimeError, 'closed'):
            console.through(b'MISSING')

    def test_bounded_output_and_deadline(self):
        console = self.channel(b'line\n123456')
        console.remaining = 10
        self.assertEqual(console.line(), b'line')
        with self.assertRaisesRegex(RuntimeError, 'output limit'):
            console.line()
        console = self.channel(b'data\n')
        console.deadline = time.monotonic() - 1
        with self.assertRaises(TimeoutError):
            console.line()

    def monitor(self, messages):
        initial = [{'QMP': {}}, {'return': {}}, {'return': {}}]
        return Monitor(self.channel(b''.join(json.dumps(m).encode() + b'\n' for m in initial + messages)))

    def test_migration_needs_reply_and_event_in_either_order(self):
        event = {'event': 'MIGRATION', 'data': {'status': 'completed'}}
        reply = {'return': {}}
        for first, second in [(event, reply), (reply, event)]:
            self.monitor([first, second]).command('migrate')
            with self.assertRaisesRegex(RuntimeError, 'closed'):
                self.monitor([first]).command('migrate')
        failed = {'event': 'MIGRATION', 'data': {'status': 'failed'}}
        with self.assertRaisesRegex(RuntimeError, 'failed'):
            self.monitor([reply, failed]).command('migrate-incoming')

    def test_comparison_keeps_line_boundaries_and_shorter_outputs(self):
        result = compare([b'secret'], [[b'a', b'b'], [b'a'], [b'ab'], [b'a', b'b'], [b'a', b'b', b'']])
        self.assertNotIn('secret', json.dumps(result))
        rows = result['branches']
        self.assertEqual([r['first_difference'] for r in rows], [None, 2, 1, None, 3])
        self.assertEqual(len({r['sha256'] for r in rows}), 4)

    def test_reject_bad_request_before_startup(self):
        for tails, split in [([b'x'], b'2'), ([b'x'] * 9, b'2'), ([b'x' * 4097, b'y'], b'2'),
                             ([b'x', b'y'], b'1'), ([b'x', b'y'], b'2\n')]:
            with self.assertRaises(ValueError):
                branch('', '', b'', tails, ready=b'1', split=split, done=b'3')

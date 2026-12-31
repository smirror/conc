"""No hypervisor, guest files or network required."""
import json
import socket
import time
import unittest
from unittest.mock import Mock, call, patch

from tools.vm_branch import Channel, ChannelClosed, Monitor, _launch, _shutdown, branch, compare


class Supervision(unittest.TestCase):
    @patch('tools.vm_branch.time.monotonic', return_value=10)
    def test_poweroff_before_quit_reply_still_requires_clean_exit(self, clock):
        qmp, process = Mock(), Mock()
        closed = ChannelClosed()
        qmp.command.side_effect = closed
        process.wait.return_value = 0
        _shutdown(qmp, process, 22)
        qmp.command.assert_called_once_with('quit')
        process.wait.assert_called_once_with(timeout=12)
        process.wait.return_value = 1
        with self.assertRaisesRegex(RuntimeError, 'did not exit cleanly') as failure:
            _shutdown(qmp, process, 22)
        self.assertIs(failure.exception.__cause__, closed)

    @patch('tools.vm_branch.signal.pthread_sigmask')
    @patch('tools.vm_branch.subprocess.Popen')
    def test_expired_shutdown_forces_kill_and_reap(self, popen, mask):
        child = popen.return_value
        child.poll.return_value = None
        with self.assertRaisesRegex(TimeoutError, 'shutdown deadline'):
            with _launch([], None, Mock(), Mock()) as process:
                _shutdown(Mock(), process, 0)
        self.assertEqual(child.method_calls, [call.poll(), call.kill(), call.wait()])

    @patch('tools.vm_branch.signal.pthread_sigmask', side_effect=[set(), KeyboardInterrupt])
    @patch('tools.vm_branch.subprocess.Popen')
    def test_pending_cancellation_on_unmask_reaps_owned_child(self, popen, mask):
        child = popen.return_value
        child.poll.return_value = None
        with self.assertRaises(KeyboardInterrupt):
            with _launch([], None, Mock(), Mock()):
                self.fail('cancelled before yield')
        self.assertEqual(child.method_calls, [call.poll(), call.kill(), call.wait()])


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

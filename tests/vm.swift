// Ephemeral Apple Silicon test guest. No NIC, shared folders, or writable disks.
import Foundation
import Virtualization

let configuration = VZVirtualMachineConfiguration()
let boot = VZLinuxBootLoader(kernelURL: URL(fileURLWithPath: CommandLine.arguments[1]))
// Do not inherit the host builder's UID as the owner of the guest root.
boot.commandLine = "console=hvc0 root=/dev/vda rootfstype=iso9660 rootflags=uid=0,gid=0 ro init=/bin/sh quiet -- /stage"
configuration.bootLoader = boot
configuration.cpuCount = 2
configuration.memorySize = 1536 * 1024 * 1024
configuration.entropyDevices = [VZVirtioEntropyDeviceConfiguration()]
let disk = try VZDiskImageStorageDeviceAttachment(url: URL(fileURLWithPath: "disk.iso"), readOnly: true)
configuration.storageDevices = [VZVirtioBlockDeviceConfiguration(attachment: disk)]
let port = VZVirtioConsoleDeviceSerialPortConfiguration()
port.attachment = VZFileHandleSerialPortAttachment(fileHandleForReading: nil, fileHandleForWriting: .standardOutput)
configuration.serialPorts = [port]
try configuration.validate()

class Observer: NSObject, VZVirtualMachineDelegate {
    func guestDidStop(_ vm: VZVirtualMachine) { exit(0) }
    func virtualMachine(_ vm: VZVirtualMachine, didStopWithError error: Error) {
        print(error)
        exit(2)
    }
}
let vm = VZVirtualMachine(configuration: configuration)
let observer = Observer()
vm.delegate = observer
vm.start { if case .failure(let error) = $0 { print(error); exit(3) } }
dispatchMain()

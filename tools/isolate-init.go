// Trusted Linux PID 1 for isolate.py. Never give the workload the serial port.
package main

import (
	"crypto/hmac"
	"crypto/sha256"
	"encoding/json"
	"errors"
	"fmt"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"syscall"
)

type report struct {
	BootID    string `json:"boot_id"`
	Network   string `json:"network"`
	Verified  bool   `json:"verified"`
	Status    int    `json:"status"`
	Output    string `json:"output"`
	Truncated bool   `json:"truncated"`
}

// os/exec serializes writes from the two streams when they use the same writer.
func (r *report) Write(p []byte) (int, error) {
	n := len(p)
	if left := 4096 - len(r.Output); n > left {
		p = p[:left]
		r.Truncated = true
	}
	r.Output += string(p)
	return n, nil
}

func offline() error {
	interfaces, err := net.Interfaces()
	if err != nil || len(interfaces) == 0 {
		return errors.New("cannot enumerate guest interfaces")
	}
	// LinuxKit creates dormant dummy, bond and tunnel devices even without a NIC.
	for _, iface := range interfaces {
		path, err := filepath.EvalSymlinks("/sys/class/net/" + iface.Name)
		if err != nil || filepath.Dir(path) != "/sys/devices/virtual/net" ||
			(iface.Name != "lo" && iface.Flags&(net.FlagUp|net.FlagRunning) != 0) {
			return fmt.Errorf("unexpected guest interface %s", iface.Name)
		}
	}
	// Ask the guest kernel to select a route to TEST-NET-1. No send or DNS.
	fd, err := syscall.Socket(syscall.AF_INET, syscall.SOCK_DGRAM, 0)
	if err != nil {
		return err
	}
	defer syscall.Close(fd)
	addr := syscall.SockaddrInet4{Port: 9, Addr: [4]byte{192, 0, 2, 1}}
	if syscall.Connect(fd, &addr) != syscall.ENETUNREACH {
		return errors.New("expected no external route in guest")
	}
	return nil
}

func run(r *report) error {
	for _, fs := range []struct{ kind, path, options string }{
		{"proc", "/proc", ""}, {"sysfs", "/sys", ""}, {"cgroup2", "/sys/fs/cgroup", ""},
		{"tmpfs", "/run", "size=128m"},
	} {
		if err := syscall.Mount(fs.kind, fs.path, fs.kind, 0, fs.options); err != nil {
			return fmt.Errorf("mount %s: %w", fs.path, err)
		}
	}
	if err := offline(); err != nil {
		return err
	}
	r.Network = "no NIC or active non-loopback; ENETUNREACH"
	boot, err := os.ReadFile("/proc/sys/kernel/random/boot_id")
	if err != nil {
		return err
	}
	r.BootID = strings.TrimSpace(string(boot))
	if err := os.WriteFile("/sys/fs/cgroup/cgroup.subtree_control", []byte("+cpu +memory +pids"), 0); err != nil {
		return err
	}
	for _, name := range []string{"/run/root", "/run/root/proc", "/run/root/bin", "/run/root/out"} {
		if err := os.Mkdir(name, 0755); err != nil {
			return err
		}
	}
	app, err := os.ReadFile("/app")
	if err != nil {
		return err
	}
	if err := os.WriteFile("/run/root/bin/app", app, 0555); err != nil {
		return err
	}
	data, err := os.ReadFile("/args")
	if err != nil {
		return err
	}
	var args []string
	if err := json.Unmarshal(data, &args); err != nil {
		return err
	}
	argv := []string{"run", "/run/root", "--config", "/profile", "--audit", "/run/audit", "--", "/bin/app"}
	cmd := exec.Command("/tera", append(argv, args...)...)
	cmd.Env = []string{}
	cmd.Stdout, cmd.Stderr = r, r
	if err := cmd.Start(); err != nil {
		return err
	}
	fmt.Println("TERA-SUPERVISOR-STARTED")
	if err := cmd.Wait(); err != nil {
		var exit *exec.ExitError
		if !errors.As(err, &exit) || !exit.Exited() {
			return err
		}
	}
	audit, err := os.ReadFile("/run/audit")
	if err != nil {
		return err
	}
	var result struct{ Verified bool }
	if err := json.Unmarshal(audit, &result); err != nil || !result.Verified {
		return errors.New("tera did not verify the pre-exec policy")
	}
	r.Verified = true
	r.Status = cmd.ProcessState.ExitCode()
	return nil
}

func main() {
	if os.Getpid() != 1 {
		os.Exit(125)
	}
	defer syscall.Reboot(syscall.LINUX_REBOOT_CMD_POWER_OFF)
	key, err := os.ReadFile("/key")
	if err != nil || len(key) != 32 {
		return
	}
	r := report{Status: 125}
	if err := run(&r); err != nil {
		// Include supervisor diagnostics in the same output budget.
		fmt.Fprint(&r, "\n", err)
	}
	body, err := json.Marshal(r)
	if err != nil {
		return
	}
	mac := hmac.New(sha256.New, key)
	mac.Write(body)
	fmt.Printf("\nTERA-RESULT %x %s\n", mac.Sum(nil), body)
}

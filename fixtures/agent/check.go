// Compiled into a Linux executable, never invoked on the host.
package main

import (
	"fmt"
	"os"
)

func main() {
	if _, err := os.Stat("/key"); !os.IsNotExist(err) {
		os.Exit(10)
	}
	if err := os.WriteFile("/bin/mutated", nil, 0600); err == nil {
		os.Exit(11)
	}
	if err := os.WriteFile("/out/result", []byte("private"), 0600); err != nil {
		os.Exit(12)
	}
	for _, c := range [][4]int{{3, 7, 2, 23}, {1, 100, 0, 100}, {0, 6, 2, 2}, {17, 4, 15, 83}, {9, 0, 7, 7}} {
		if got := total(c[0], c[1], c[2]); got != c[3] {
			fmt.Printf("total(%d,%d,%d): got %d, want %d\n", c[0], c[1], c[2], got, c[3])
			os.Exit(1)
		}
	}
	fmt.Println("5 cases passed")
}

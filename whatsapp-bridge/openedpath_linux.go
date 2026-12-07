package main

import (
	"fmt"
	"os"
)

// openedPath asks the kernel where an open file really is (/proc/self/fd).
func openedPath(f *os.File) (string, error) {
	return os.Readlink(fmt.Sprintf("/proc/self/fd/%d", f.Fd()))
}

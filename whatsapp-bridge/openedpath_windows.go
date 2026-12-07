package main

import (
	"os"
	"strings"

	"golang.org/x/sys/windows"
)

// openedPath asks Windows where an open file really is.
func openedPath(f *os.File) (string, error) {
	buf := make([]uint16, windows.MAX_LONG_PATH)
	n, err := windows.GetFinalPathNameByHandle(windows.Handle(f.Fd()), &buf[0], uint32(len(buf)), 0)
	if err != nil {
		return "", err
	}
	p := windows.UTF16ToString(buf[:n])
	if strings.HasPrefix(p, `\\?\UNC\`) {
		return `\\` + p[len(`\\?\UNC\`):], nil
	}
	return strings.TrimPrefix(p, `\\?\`), nil
}

func hardLinks(info os.FileInfo) uint64 { return 1 }

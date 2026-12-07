//go:build !windows

package main

import (
	"os"
	"syscall"
)

// hardLinks counts the names a file has; a second name could be a link to a
// file in a folder that may not be sent from.
func hardLinks(info os.FileInfo) uint64 {
	if st, ok := info.Sys().(*syscall.Stat_t); ok {
		return uint64(st.Nlink)
	}
	return 1
}

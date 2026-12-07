//go:build !darwin && !linux && !windows

package main

import (
	"errors"
	"os"
)

func openedPath(f *os.File) (string, error) {
	return "", errors.New("not supported on this system")
}

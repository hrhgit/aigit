//go:build !darwin && !linux

package multi

import "os"

func (w *RefWatch) sleep(*os.File) (bool, error) {
	return false, os.ErrInvalid
}

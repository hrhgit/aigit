//go:build unix && !darwin

package kit

func groupFinished(int) bool { return false }

//go:build !darwin && !linux

package main

func isWSL() bool                               { return false }
func probe() error                              { return unsupported }
func snapshot(uid uint32) (processTable, error) { return processTable{}, unsupported }

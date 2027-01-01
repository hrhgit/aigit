package main

import kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"

const (
	privateFile = ".aigit/files/private"
	cacheFile   = ".aigit/files/cache"
)

type matcher = kit.FileMatcher

var readRules = kit.ReadFileRules

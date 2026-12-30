module github.com/hrhgit/aigit

go 1.27

ignore ./target

require (
	github.com/spf13/pflag v1.1.0
	golang.org/x/sys v0.51.0
)

require (
	github.com/kisielk/errcheck v1.30.0 // indirect
	github.com/nishanths/exhaustive v0.18.0 // indirect
	golang.org/x/mod v0.43.0 // indirect
	golang.org/x/sync v0.25.0 // indirect
	golang.org/x/tools v0.53.0 // indirect
)

tool (
	github.com/kisielk/errcheck
	github.com/nishanths/exhaustive/cmd/exhaustive
)

// Package page 把与 aigit-site 共用的工作记录页直接编入 Go 程序。
package page

import _ "embed"

//go:embed base.css
var BaseCSS string

//go:embed work.css
var WorkCSS string

//go:embed work.html
var WorkHTML string

//go:embed work.js
var WorkJS string

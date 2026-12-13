// Command textkit-driver is the textkit-go target driver: the tool's driver package linked
// with the staged target package into one executable, which `prepare` builds and the
// manifest launches as the prepared artifact `driver`.
package main

import (
	"os"

	"github.com/ersn-dev/ata-protocol/tools/textkit-go/driver"
	textkit "textkit-go-target"
)

func main() {
	os.Exit(driver.Serve(os.Stdin, os.Stdout, textkit.Call))
}

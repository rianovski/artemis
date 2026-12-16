package main

import (
	"os"

	"artemis.local/grafana-artemis-app/pkg/plugin"
	"github.com/grafana/grafana-plugin-sdk-go/backend"
	"github.com/grafana/grafana-plugin-sdk-go/backend/app"
)

func main() {
	if err := app.Manage(plugin.ID, plugin.New, app.ManageOpts{GRPCSettings: backend.GRPCSettings{MaxReceiveMsgSize: 256 << 10, MaxSendMsgSize: 5 << 20}}); err != nil {
		os.Exit(1)
	}
}

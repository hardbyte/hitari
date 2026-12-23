// The backend of Hītari's Grafana plugin. It reads and writes Hītari's resources, in the cluster
// that Grafana runs in or in others, as whoever is signed in to Grafana.
package main

import (
	"context"
	"os"

	"github.com/grafana/grafana-plugin-sdk-go/backend"
	"github.com/grafana/grafana-plugin-sdk-go/backend/app"
	"github.com/grafana/grafana-plugin-sdk-go/backend/instancemgmt"
	"github.com/grafana/grafana-plugin-sdk-go/backend/log"
	"github.com/grafana/grafana-plugin-sdk-go/backend/resource/httpadapter"
)

type plugin struct{ backend.CallResourceHandler }

func start(_ context.Context, settings backend.AppInstanceSettings) (instancemgmt.Instance, error) {
	clusters, err := clustersOf(settings)
	if err != nil {
		log.DefaultLogger.Error("Can't use the settings", "error", err)
		return nil, err
	}
	return &plugin{httpadapter.New(routes(clusters))}, nil
}

func main() {
	if err := app.Manage("hardbyte-hitari-app", start, app.ManageOpts{}); err != nil {
		log.DefaultLogger.Error(err.Error())
		os.Exit(1)
	}
}

// Load generator: livekit-cli's `lk load-test` engine without the CLI's
// audio/console dependencies.
package main

import (
	"context"
	"flag"
	"log"
	"time"

	"github.com/livekit/livekit-cli/v2/pkg/loadtester"
	"github.com/livekit/livekit-cli/v2/pkg/util"
)

func main() {
	url := flag.String("url", "ws://localhost:7880", "server url")
	room := flag.String("room", "load", "room name")
	videoPubs := flag.Int("video-publishers", 1, "video publishers")
	audioPubs := flag.Int("audio-publishers", 0, "audio publishers")
	subs := flag.Int("subscribers", 10, "subscribers")
	dur := flag.Duration("duration", 30*time.Second, "test duration")
	res := flag.String("resolution", "high", "video resolution: low|medium|high")
	codec := flag.String("codec", "", "video codec (vp8, h264)")
	simulcast := flag.Bool("simulcast", true, "publish simulcast")
	rate := flag.Float64("num-per-second", 10, "participants started per second")
	flag.Parse()
	util.SetDefault(util.NewPrinter(nil, nil, false))

	lt := loadtester.NewLoadTest(loadtester.Params{
		VideoPublishers: *videoPubs,
		AudioPublishers: *audioPubs,
		Subscribers:     *subs,
		VideoResolution: *res,
		VideoCodec:      *codec,
		Duration:        *dur,
		NumPerSecond:    *rate,
		Simulcast:       *simulcast,
		TesterParams: loadtester.TesterParams{
			URL:            *url,
			APIKey:         "devkey",
			APISecret:      "secret",
			Room:           *room,
			IdentityPrefix: "lt",
		},
	})
	if err := lt.Run(context.Background()); err != nil {
		log.Fatal(err)
	}
}

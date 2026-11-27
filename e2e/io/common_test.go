// End-to-end tests for the egress, ingress and SIP services: LiveKit's own
// workers (livekit/egress, livekit/ingress, livekit/sip containers) talk to
// the server over psrpc/Redis while the official Go SDK drives the APIs.
//
// They need the workers running (see e2e/run-egress.sh, run-ingress.sh,
// run-sip.sh) and are skipped unless IO_E2E names the service under test.
package io

import (
	"context"
	"errors"
	"io"
	"net/http"
	"os"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/livekit/protocol/auth"
	"github.com/livekit/protocol/livekit"
	"github.com/livekit/protocol/webhook"
	lksdk "github.com/livekit/server-sdk-go/v2"
	"github.com/pion/webrtc/v4"
	"github.com/pion/webrtc/v4/pkg/media"
	"github.com/pion/webrtc/v4/pkg/media/ivfreader"
	"github.com/pion/webrtc/v4/pkg/media/oggreader"
	"github.com/stretchr/testify/require"
)

const (
	host      = "http://localhost:7880"
	wsHost    = "ws://localhost:7880"
	apiKey    = "devkey"
	apiSecret = "secret"
)

func requireService(t *testing.T, name string) {
	if !strings.Contains(os.Getenv("IO_E2E"), name) {
		t.Skipf("IO_E2E does not include %s (run e2e/run-%s.sh)", name, name)
	}
}

type hookSink struct {
	mu     sync.Mutex
	events []*livekit.WebhookEvent
}

func (h *hookSink) find(pred func(*livekit.WebhookEvent) bool) *livekit.WebhookEvent {
	h.mu.Lock()
	defer h.mu.Unlock()
	for _, e := range h.events {
		if pred(e) {
			return e
		}
	}
	return nil
}

func (h *hookSink) wait(t *testing.T, d time.Duration, what string, pred func(*livekit.WebhookEvent) bool) *livekit.WebhookEvent {
	deadline := time.Now().Add(d)
	for time.Now().Before(deadline) {
		if e := h.find(pred); e != nil {
			return e
		}
		time.Sleep(100 * time.Millisecond)
	}
	t.Fatalf("webhook %s not received", what)
	return nil
}

func startHooks(t *testing.T) *hookSink {
	sink := &hookSink{}
	provider := auth.NewSimpleKeyProvider(apiKey, apiSecret)
	srv := &http.Server{Addr: "127.0.0.1:18080", Handler: http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		ev, err := webhook.ReceiveWebhookEvent(r, provider)
		if err != nil {
			t.Errorf("webhook verification failed: %v", err)
			w.WriteHeader(400)
			return
		}
		sink.mu.Lock()
		sink.events = append(sink.events, ev)
		sink.mu.Unlock()
	})}
	go srv.ListenAndServe()
	t.Cleanup(func() { srv.Close() })
	return sink
}

func connect(t *testing.T, room, identity string) *lksdk.Room {
	r, err := lksdk.ConnectToRoom(wsHost, lksdk.ConnectInfo{
		APIKey: apiKey, APISecret: apiSecret, RoomName: room, ParticipantIdentity: identity,
	}, lksdk.NewRoomCallback())
	require.NoError(t, err)
	t.Cleanup(r.Disconnect)
	return r
}

// Publish looping VP8 (from an IVF file) and Opus (from an Ogg file).
func publishMedia(t *testing.T, r *lksdk.Room, ivfPath, oggPath string) (video, audio *lksdk.LocalTrackPublication) {
	ctx, cancel := context.WithCancel(context.Background())
	t.Cleanup(cancel)
	if ivfPath != "" {
		track, err := lksdk.NewLocalSampleTrack(webrtc.RTPCodecCapability{MimeType: webrtc.MimeTypeVP8, ClockRate: 90000})
		require.NoError(t, err)
		go loopIVF(ctx, track, ivfPath)
		video, err = r.LocalParticipant.PublishTrack(track, &lksdk.TrackPublicationOptions{
			Name: "camera", Source: livekit.TrackSource_CAMERA, VideoWidth: 640, VideoHeight: 360,
		})
		require.NoError(t, err)
	}
	if oggPath != "" {
		track, err := lksdk.NewLocalSampleTrack(webrtc.RTPCodecCapability{MimeType: webrtc.MimeTypeOpus, ClockRate: 48000, Channels: 2})
		require.NoError(t, err)
		go loopOgg(ctx, track, oggPath)
		audio, err = r.LocalParticipant.PublishTrack(track, &lksdk.TrackPublicationOptions{
			Name: "mic", Source: livekit.TrackSource_MICROPHONE,
		})
		require.NoError(t, err)
	}
	return video, audio
}

type sampleSink interface {
	WriteSample(media.Sample, *lksdk.SampleWriteOptions) error
}

func loopIVF(ctx context.Context, track sampleSink, path string) {
	for ctx.Err() == nil {
		f, err := os.Open(path)
		if err != nil {
			return
		}
		rd, hdr, err := ivfreader.NewWith(f)
		if err != nil {
			f.Close()
			return
		}
		frame := time.Duration(float64(time.Second) * float64(hdr.TimebaseNumerator) / float64(hdr.TimebaseDenominator))
		tick := time.NewTicker(frame)
		for ctx.Err() == nil {
			b, _, err := rd.ParseNextFrame()
			if errors.Is(err, io.EOF) || err != nil {
				break
			}
			<-tick.C
			_ = track.WriteSample(media.Sample{Data: b, Duration: frame}, nil)
		}
		tick.Stop()
		f.Close()
	}
}

func loopOgg(ctx context.Context, track sampleSink, path string) {
	for ctx.Err() == nil {
		f, err := os.Open(path)
		if err != nil {
			return
		}
		rd, _, err := oggreader.NewWith(f)
		if err != nil {
			f.Close()
			return
		}
		var last uint64
		tick := time.NewTicker(20 * time.Millisecond)
		for ctx.Err() == nil {
			page, hdr, err := rd.ParseNextPage()
			if err != nil {
				break
			}
			if hdr.GranulePosition == 0 || hdr.GranulePosition < last {
				continue // header pages
			}
			samples := hdr.GranulePosition - last
			last = hdr.GranulePosition
			d := time.Duration(float64(samples)/48000*1000) * time.Millisecond
			<-tick.C
			_ = track.WriteSample(media.Sample{Data: page, Duration: d}, nil)
		}
		tick.Stop()
		f.Close()
	}
}

// A Twirp call whose token lacks the service's grant is unauthenticated.
func requireUnauthenticated(t *testing.T, path string, grant *auth.VideoGrant) {
	at := auth.NewAccessToken(apiKey, apiSecret).SetVideoGrant(grant)
	tok, err := at.ToJWT()
	require.NoError(t, err)
	req, _ := http.NewRequest("POST", host+path, strings.NewReader("{}"))
	req.Header.Set("Content-Type", "application/json")
	req.Header.Set("Authorization", "Bearer "+tok)
	res, err := http.DefaultClient.Do(req)
	require.NoError(t, err)
	body, _ := io.ReadAll(res.Body)
	res.Body.Close()
	require.Equal(t, 401, res.StatusCode, string(body))
	require.Contains(t, string(body), `"unauthenticated"`)
}

func waitFor(t *testing.T, d time.Duration, what string, cond func() bool) {
	deadline := time.Now().Add(d)
	for time.Now().Before(deadline) {
		if cond() {
			return
		}
		time.Sleep(200 * time.Millisecond)
	}
	t.Fatalf("timed out waiting for %s", what)
}

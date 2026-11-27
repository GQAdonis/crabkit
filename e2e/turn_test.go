package e2e

import (
	"os"
	"sync"
	"testing"
	"time"

	lksdk "github.com/livekit/server-sdk-go/v2"
	"github.com/pion/webrtc/v4"
	"github.com/pion/webrtc/v4/pkg/media"
	"github.com/stretchr/testify/require"
)

// Relay-only clients (no host/srflx candidates): media and data must flow
// through the embedded TURN server (see e2e/run-turn.sh).
func TestTURNRelayOnly(t *testing.T) {
	if os.Getenv("TURN_E2E") == "" {
		t.Skip("TURN_E2E not set")
	}
	room := "turn-" + time.Now().Format("150405.000")
	relay := lksdk.WithICETransportPolicy(webrtc.ICETransportPolicyRelay)
	info := func(id string) lksdk.ConnectInfo {
		return lksdk.ConnectInfo{APIKey: apiKey, APISecret: apiSecret, RoomName: room, ParticipantIdentity: id}
	}
	pub, err := lksdk.ConnectToRoom(wsHost, info("pub"), &lksdk.RoomCallback{}, relay)
	require.NoError(t, err)
	defer pub.Disconnect()
	track, err := lksdk.NewLocalTrack(webrtc.RTPCodecCapability{MimeType: webrtc.MimeTypeOpus, ClockRate: 48000, Channels: 2})
	require.NoError(t, err)
	stop := make(chan struct{})
	defer close(stop)
	track.OnBind(func() {
		go func() {
			for {
				select {
				case <-stop:
					return
				case <-time.After(20 * time.Millisecond):
					_ = track.WriteSample(media.Sample{Data: []byte{0xf8, 0xff, 0xfe}, Duration: 20 * time.Millisecond}, nil)
				}
			}
		}()
	})
	_, err = pub.LocalParticipant.PublishTrack(track, &lksdk.TrackPublicationOptions{Name: "mic"})
	require.NoError(t, err)

	var once sync.Once
	got := make(chan struct{})
	sub, err := lksdk.ConnectToRoom(wsHost, info("sub"), &lksdk.RoomCallback{
		ParticipantCallback: lksdk.ParticipantCallback{
			OnTrackSubscribed: func(tr *webrtc.TrackRemote, _ *lksdk.RemoteTrackPublication, _ *lksdk.RemoteParticipant) {
				go func() {
					for i := 0; i < 10; i++ {
						if _, _, err := tr.ReadRTP(); err != nil {
							return
						}
					}
					once.Do(func() { close(got) })
				}()
			},
		},
	}, relay)
	require.NoError(t, err)
	defer sub.Disconnect()
	select {
	case <-got:
	case <-time.After(15 * time.Second):
		t.Fatal("no media through TURN")
	}

	// with a relay-only policy pion gathers relay candidates only: media
	// arriving at all means it went through TURN
}

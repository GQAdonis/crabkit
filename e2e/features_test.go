package e2e

import (
	"context"
	"net/http"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/livekit/protocol/auth"
	"github.com/livekit/protocol/livekit"
	lksdk "github.com/livekit/server-sdk-go/v2"
	"github.com/pion/webrtc/v4"
	"github.com/pion/webrtc/v4/pkg/media"
	"github.com/stretchr/testify/require"
	"github.com/twitchtv/twirp"
)

func connect(t *testing.T, room, id string, cb *lksdk.RoomCallback) *lksdk.Room {
	t.Helper()
	r, err := lksdk.ConnectToRoom(wsHost, lksdk.ConnectInfo{
		APIKey: apiKey, APISecret: apiSecret, RoomName: room, ParticipantIdentity: id,
	}, cb)
	require.NoError(t, err)
	t.Cleanup(r.Disconnect)
	return r
}

// RoomService.PerformRpc reaches a participant's registered handler and
// returns its payload; handler errors and unknown methods map to Twirp errors.
func TestPerformRpc(t *testing.T) {
	room := "rpc-" + time.Now().Format("150405.000")
	r := connect(t, room, "callee", &lksdk.RoomCallback{})
	var caller atomic.Value
	require.NoError(t, r.RegisterRpcMethod("greet", func(d lksdk.RpcInvocationData) (string, error) {
		caller.Store(d.CallerIdentity)
		return "hello " + d.Payload, nil
	}))
	require.NoError(t, r.RegisterRpcMethod("fail", func(d lksdk.RpcInvocationData) (string, error) {
		return "", lksdk.NewRpcError(4001, "nope", nil)
	}))

	rs := livekit.NewRoomServiceProtobufClient(host, http.DefaultClient)
	at := auth.NewAccessToken(apiKey, apiSecret).SetVideoGrant(&auth.VideoGrant{RoomAdmin: true, Room: room})
	tok, err := at.ToJWT()
	require.NoError(t, err)
	hdr := http.Header{}
	hdr.Set("Authorization", "Bearer "+tok)
	ctx, err := twirp.WithHTTPRequestHeaders(context.Background(), hdr)
	require.NoError(t, err)
	res, err := rs.PerformRpc(ctx, &livekit.PerformRpcRequest{Room: room, DestinationIdentity: "callee", Method: "greet", Payload: "crab"})
	require.NoError(t, err)
	require.Equal(t, "hello crab", res.Payload)
	require.NotEmpty(t, caller.Load())

	_, err = rs.PerformRpc(ctx, &livekit.PerformRpcRequest{Room: room, DestinationIdentity: "callee", Method: "fail"})
	require.Error(t, err)
	require.Contains(t, err.Error(), "4001")

	_, err = rs.PerformRpc(ctx, &livekit.PerformRpcRequest{Room: room, DestinationIdentity: "callee", Method: "missing"})
	require.Error(t, err)
	require.Contains(t, err.Error(), "1400")

	_, err = rs.PerformRpc(ctx, &livekit.PerformRpcRequest{Room: room, DestinationIdentity: "nobody", Method: "greet"})
	require.Error(t, err)

	_, err = rs.PerformRpc(ctx, &livekit.PerformRpcRequest{Room: room, DestinationIdentity: "callee", Method: "greet", Payload: strings.Repeat("x", 16*1024)})
	require.Error(t, err)
	require.Contains(t, err.Error(), "1402")
}

// Participant-to-participant RPC still flows through the server untouched.
func TestPeerRpc(t *testing.T) {
	room := "prpc-" + time.Now().Format("150405.000")
	callee := connect(t, room, "callee", &lksdk.RoomCallback{})
	require.NoError(t, callee.RegisterRpcMethod("echo", func(d lksdk.RpcInvocationData) (string, error) {
		return d.CallerIdentity + ":" + d.Payload, nil
	}))
	caller := connect(t, room, "caller", &lksdk.RoomCallback{})
	time.Sleep(300 * time.Millisecond)
	res, err := caller.LocalParticipant.PerformRpc(lksdk.PerformRpcParams{DestinationIdentity: "callee", Method: "echo", Payload: "x"})
	require.NoError(t, err)
	require.Equal(t, "caller:x", *res)
}

// A publisher restricting its tracks keeps them from a subscriber until it
// grants access.
func TestSubscriptionPermissions(t *testing.T) {
	room := "perm-" + time.Now().Format("150405.000")
	pub := connect(t, room, "pub", &lksdk.RoomCallback{})
	pub.LocalParticipant.SetSubscriptionPermission(&livekit.SubscriptionPermission{AllParticipants: false})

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
	connect(t, room, "sub", &lksdk.RoomCallback{
		ParticipantCallback: lksdk.ParticipantCallback{
			OnTrackSubscribed: func(tr *webrtc.TrackRemote, _ *lksdk.RemoteTrackPublication, _ *lksdk.RemoteParticipant) {
				go func() {
					if _, _, err := tr.ReadRTP(); err == nil {
						once.Do(func() { close(got) })
					}
				}()
			},
		},
	})
	select {
	case <-got:
		t.Fatal("subscriber received a track it is not permitted to")
	case <-time.After(2 * time.Second):
	}

	pub.LocalParticipant.SetSubscriptionPermission(&livekit.SubscriptionPermission{
		TrackPermissions: []*livekit.TrackPermission{{ParticipantIdentity: "sub", AllTracks: true}},
	})
	select {
	case <-got:
	case <-time.After(10 * time.Second):
		t.Fatal("subscriber did not receive the track after being granted access")
	}
}

// Every participant learns its own connection quality.
func TestConnectionQuality(t *testing.T) {
	room := "cq-" + time.Now().Format("150405.000")
	got := make(chan livekit.ConnectionQuality, 4)
	connect(t, room, "a", &lksdk.RoomCallback{
		ParticipantCallback: lksdk.ParticipantCallback{
			OnConnectionQualityChanged: func(u *livekit.ConnectionQualityInfo, _ lksdk.Participant) {
				select {
				case got <- u.Quality:
				default:
				}
			},
		},
	})
	select {
	case q := <-got:
		require.Equal(t, livekit.ConnectionQuality_EXCELLENT, q)
	case <-time.After(12 * time.Second):
		t.Fatal("no connection quality update")
	}
}

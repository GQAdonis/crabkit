// End-to-end tests for the RoomService Twirp API and webhooks, using LiveKit's
// official Go server SDK and webhook verifier against a running server.
//
// The server must run with keys `devkey: secret` and webhooks pointed at
// http://127.0.0.1:18080 (see e2e/run.sh).
package e2e

import (
	"bytes"
	"context"
	"io"
	"net/http"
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
	"github.com/stretchr/testify/require"
)

const (
	host      = "http://localhost:7880"
	wsHost    = "ws://localhost:7880"
	apiKey    = "devkey"
	apiSecret = "secret"
)

type hookSink struct {
	mu     sync.Mutex
	events []*livekit.WebhookEvent
}

func (h *hookSink) has(event, room string) bool {
	h.mu.Lock()
	defer h.mu.Unlock()
	for _, e := range h.events {
		if e.Event == event && (room == "" || e.GetRoom().GetName() == room) {
			return true
		}
	}
	return false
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

func TestRoomServiceAndWebhooks(t *testing.T) {
	hooks := startHooks(t)
	ctx := context.Background()
	rs := lksdk.NewRoomServiceClient(host, apiKey, apiSecret)
	roomName := "api-room-" + time.Now().Format("150405.000")

	room, err := rs.CreateRoom(ctx, &livekit.CreateRoomRequest{Name: roomName, Metadata: "m0", EmptyTimeout: 60})
	require.NoError(t, err)
	require.Equal(t, roomName, room.Name)
	require.True(t, strings.HasPrefix(room.Sid, "RM_"))
	require.Equal(t, "m0", room.Metadata)
	require.Eventually(t, func() bool { return hooks.has("room_started", roomName) }, 5*time.Second, 50*time.Millisecond)

	list, err := rs.ListRooms(ctx, &livekit.ListRoomsRequest{Names: []string{roomName}})
	require.NoError(t, err)
	require.Len(t, list.Rooms, 1)

	// a participant that publishes audio
	var dataGot, metaGot, roomMetaGot sync.WaitGroup
	dataGot.Add(1)
	metaGot.Add(1)
	roomMetaGot.Add(1)
	disconnected := make(chan livekit.DisconnectReason, 1)
	var once1, once2, once3 sync.Once
	alice, err := lksdk.ConnectToRoom(wsHost, lksdk.ConnectInfo{
		APIKey: apiKey, APISecret: apiSecret, RoomName: roomName, ParticipantIdentity: "alice",
	}, &lksdk.RoomCallback{
		ParticipantCallback: lksdk.ParticipantCallback{
			OnDataPacket: func(data lksdk.DataPacket, params lksdk.DataReceiveParams) {
				if u, ok := data.(*lksdk.UserDataPacket); ok && string(u.Payload) == "hello" && u.Topic == "t" {
					once1.Do(dataGot.Done)
				}
			},
		},
		OnRoomMetadataChanged: func(m string) {
			if m == "room-meta" {
				once3.Do(roomMetaGot.Done)
			}
		},
		OnDisconnectedWithReason: func(reason lksdk.DisconnectionReason) {
			select {
			case disconnected <- livekit.DisconnectReason_PARTICIPANT_REMOVED:
			default:
			}
		},
	})
	require.NoError(t, err)
	alice.LocalParticipant.Callback.OnMetadataChanged = func(old string, p lksdk.Participant) {
		if p.Metadata() == "updated" {
			once2.Do(metaGot.Done)
		}
	}
	track, err := lksdk.NewLocalTrack(webrtc.RTPCodecCapability{MimeType: webrtc.MimeTypeOpus, ClockRate: 48000, Channels: 2})
	require.NoError(t, err)
	stop := make(chan struct{})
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
	defer close(stop)
	pub, err := alice.LocalParticipant.PublishTrack(track, &lksdk.TrackPublicationOptions{Name: "mic", Source: livekit.TrackSource_MICROPHONE})
	require.NoError(t, err)

	require.Eventually(t, func() bool { return hooks.has("participant_joined", roomName) }, 5*time.Second, 50*time.Millisecond)
	require.Eventually(t, func() bool { return hooks.has("track_published", roomName) }, 5*time.Second, 50*time.Millisecond)

	parts, err := rs.ListParticipants(ctx, &livekit.ListParticipantsRequest{Room: roomName})
	require.NoError(t, err)
	require.Len(t, parts.Participants, 1)
	require.Equal(t, "alice", parts.Participants[0].Identity)
	require.Equal(t, livekit.ParticipantInfo_ACTIVE, parts.Participants[0].State)
	require.Len(t, parts.Participants[0].Tracks, 1)
	require.Equal(t, pub.SID(), parts.Participants[0].Tracks[0].Sid)

	p, err := rs.GetParticipant(ctx, &livekit.RoomParticipantIdentity{Room: roomName, Identity: "alice"})
	require.NoError(t, err)
	require.True(t, strings.HasPrefix(p.Sid, "PA_"))
	require.True(t, p.IsPublisher)

	_, err = rs.GetParticipant(ctx, &livekit.RoomParticipantIdentity{Room: roomName, Identity: "nobody"})
	require.Error(t, err)
	require.Contains(t, err.Error(), "not_found")

	up, err := rs.UpdateParticipant(ctx, &livekit.UpdateParticipantRequest{Room: roomName, Identity: "alice", Metadata: "updated", Attributes: map[string]string{"a": "1"}})
	require.NoError(t, err)
	require.Equal(t, "updated", up.Metadata)
	require.Equal(t, "1", up.Attributes["a"])
	waitTimeout(t, &metaGot, 5*time.Second, "metadata update")

	mute, err := rs.MutePublishedTrack(ctx, &livekit.MuteRoomTrackRequest{Room: roomName, Identity: "alice", TrackSid: pub.SID(), Muted: true})
	require.NoError(t, err)
	require.True(t, mute.Track.Muted)

	_, err = rs.SendData(ctx, &livekit.SendDataRequest{Room: roomName, Data: []byte("hello"), Kind: livekit.DataPacket_RELIABLE, Topic: ptr("t")})
	require.NoError(t, err)
	waitTimeout(t, &dataGot, 5*time.Second, "SendData delivery")

	rm, err := rs.UpdateRoomMetadata(ctx, &livekit.UpdateRoomMetadataRequest{Room: roomName, Metadata: "room-meta"})
	require.NoError(t, err)
	require.Equal(t, "room-meta", rm.Metadata)
	waitTimeout(t, &roomMetaGot, 5*time.Second, "room metadata update")

	_, err = rs.RemoveParticipant(ctx, &livekit.RoomParticipantIdentity{Room: roomName, Identity: "alice"})
	require.NoError(t, err)
	select {
	case <-disconnected:
	case <-time.After(5 * time.Second):
		t.Fatal("alice was not disconnected")
	}
	require.Eventually(t, func() bool { return hooks.has("participant_left", roomName) }, 5*time.Second, 50*time.Millisecond)

	_, err = rs.DeleteRoom(ctx, &livekit.DeleteRoomRequest{Room: roomName})
	require.NoError(t, err)
	require.Eventually(t, func() bool { return hooks.has("room_finished", roomName) }, 5*time.Second, 50*time.Millisecond)

	_, err = rs.DeleteRoom(ctx, &livekit.DeleteRoomRequest{Room: roomName})
	require.Error(t, err)
}

// Twirp JSON responses use proto field names with defaults emitted.
func TestTwirpJSONDialect(t *testing.T) {
	at := auth.NewAccessToken(apiKey, apiSecret)
	at.SetVideoGrant(&auth.VideoGrant{RoomCreate: true, RoomList: true})
	tok, err := at.ToJWT()
	require.NoError(t, err)
	req, _ := http.NewRequest("POST", host+"/twirp/livekit.RoomService/CreateRoom", bytes.NewBufferString(`{"name":"json-room"}`))
	req.Header.Set("Content-Type", "application/json")
	req.Header.Set("Authorization", "Bearer "+tok)
	resp, err := http.DefaultClient.Do(req)
	require.NoError(t, err)
	body, _ := io.ReadAll(resp.Body)
	require.Equal(t, 200, resp.StatusCode, string(body))
	require.Contains(t, string(body), `"num_participants":0`)
	require.Contains(t, string(body), `"empty_timeout":`)

	// unauthenticated → twirp error JSON
	req, _ = http.NewRequest("POST", host+"/twirp/livekit.RoomService/ListRooms", bytes.NewBufferString(`{}`))
	req.Header.Set("Content-Type", "application/json")
	resp, err = http.DefaultClient.Do(req)
	require.NoError(t, err)
	body, _ = io.ReadAll(resp.Body)
	require.Equal(t, 401, resp.StatusCode)
	require.Contains(t, string(body), `"code":"unauthenticated"`)
}

func ptr[T any](v T) *T { return &v }

func waitTimeout(t *testing.T, wg *sync.WaitGroup, d time.Duration, what string) {
	done := make(chan struct{})
	go func() { wg.Wait(); close(done) }()
	select {
	case <-done:
	case <-time.After(d):
		t.Fatalf("timed out waiting for %s", what)
	}
}

package e2e

import (
	"context"
	"fmt"
	"net/http"
	"os"
	"path/filepath"
	"slices"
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
	"github.com/pion/webrtc/v4/pkg/media/ivfreader"
	"github.com/stretchr/testify/require"
	"github.com/twitchtv/twirp"
)

// RoomService client whose token carries roomAdmin for `room` and
// destinationRoom `dest` (EnsureDestRoomPermission).
func destRoomClient(t *testing.T, room, dest string) (livekit.RoomService, context.Context) {
	return destRoomClientAt(t, host, room, dest)
}

func destRoomClientAt(t *testing.T, httpURL, room, dest string) (livekit.RoomService, context.Context) {
	tok, err := auth.NewAccessToken(apiKey, apiSecret).
		SetVideoGrant(&auth.VideoGrant{RoomAdmin: true, Room: room, DestinationRoom: dest}).ToJWT()
	require.NoError(t, err)
	hdr := http.Header{}
	hdr.Set("Authorization", "Bearer "+tok)
	ctx, err := twirp.WithHTTPRequestHeaders(context.Background(), hdr)
	require.NoError(t, err)
	return livekit.NewRoomServiceProtobufClient(httpURL, http.DefaultClient), ctx
}

// An audio publisher that writes Opus silence until the test ends.
func publishMic(t *testing.T, r *lksdk.Room, name string) *lksdk.LocalTrackPublication {
	return publishMicLevel(t, r, name, nil)
}

// publishMic with an audio-level header on every packet (lower = louder).
func publishMicLevel(t *testing.T, r *lksdk.Room, name string, level *uint8) *lksdk.LocalTrackPublication {
	track, err := lksdk.NewLocalSampleTrack(webrtc.RTPCodecCapability{MimeType: webrtc.MimeTypeOpus, ClockRate: 48000, Channels: 2})
	require.NoError(t, err)
	stop := make(chan struct{})
	t.Cleanup(func() { close(stop) })
	go func() {
		for {
			select {
			case <-stop:
				return
			case <-time.After(20 * time.Millisecond):
				var opts *lksdk.SampleWriteOptions
				if level != nil {
					opts = &lksdk.SampleWriteOptions{AudioLevel: level}
				}
				_ = track.WriteSample(media.Sample{Data: []byte{0xf8, 0xff, 0xfe}, Duration: 20 * time.Millisecond}, opts)
			}
		}
	}()
	pub, err := r.LocalParticipant.PublishTrack(track, &lksdk.TrackPublicationOptions{Name: name})
	require.NoError(t, err)
	return pub
}

// Counts RTP packets received from each remote identity.
type rtpCounter struct {
	mu sync.Mutex
	n  map[string]*atomic.Int64
}

func (c *rtpCounter) get(id string) *atomic.Int64 {
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.n == nil {
		c.n = map[string]*atomic.Int64{}
	}
	if c.n[id] == nil {
		c.n[id] = &atomic.Int64{}
	}
	return c.n[id]
}

func (c *rtpCounter) onTrack(tr *webrtc.TrackRemote, _ *lksdk.RemoteTrackPublication, rp *lksdk.RemoteParticipant) {
	n := c.get(rp.Identity())
	byKind := c.get(rp.Identity() + "/" + tr.Kind().String())
	go func() {
		for {
			if _, _, err := tr.ReadRTP(); err != nil {
				return
			}
			n.Add(1)
			byKind.Add(1)
		}
	}()
}

func identities(ps []*livekit.ParticipantInfo) []string {
	var out []string
	for _, p := range ps {
		out = append(out, p.Identity)
	}
	return out
}

func joinRoom(t *testing.T, room, identity string, cb *lksdk.RoomCallback) *lksdk.Room {
	return joinRoomAt(t, wsHost, room, identity, cb)
}

func joinRoomAt(t *testing.T, wsURL, room, identity string, cb *lksdk.RoomCallback) *lksdk.Room {
	r, err := lksdk.ConnectToRoom(wsURL, lksdk.ConnectInfo{APIKey: apiKey, APISecret: apiSecret, RoomName: room, ParticipantIdentity: identity}, cb)
	require.NoError(t, err)
	t.Cleanup(r.Disconnect)
	return r
}

// MoveParticipant (LiveKit Cloud semantics): the participant leaves its room
// and joins the destination with its tracks; it gets the new room and a token
// for it (RoomMovedResponse), and media flows both ways in the new room.
func TestMoveParticipant(t *testing.T) {
	src := fmt.Sprintf("move-src-%d", time.Now().UnixNano())
	dest := src + "-dest"
	api, ctx := destRoomClient(t, src, dest)
	if os.Getenv("E2E_SERVER") == "livekit" {
		// open-source livekit-server has no implementation
		joinRoom(t, src, "x", lksdk.NewRoomCallback())
		_, err := api.MoveParticipant(ctx, &livekit.MoveParticipantRequest{Room: src, Identity: "x", DestinationRoom: dest})
		t.Logf("livekit-server: %v", err)
		require.ErrorContains(t, err, "not implemented")
		return
	}

	// the mover, publishing, with a watcher in its room
	var moved atomic.Value
	var movedOnce sync.Once
	movedCh := make(chan struct{})
	moverRTP := &rtpCounter{}
	moverCB := lksdk.NewRoomCallback()
	moverCB.OnRoomMovedWithSID = func(name, sid, token string) {
		moved.Store([]string{name, sid, token})
		movedOnce.Do(func() { close(movedCh) })
	}
	moverCB.ParticipantCallback.OnTrackSubscribed = moverRTP.onTrack
	mover := joinRoom(t, src, "mover", moverCB)
	publishMic(t, mover, "mover-mic")

	watcherCB := lksdk.NewRoomCallback()
	moverLeft := make(chan struct{})
	var leftOnce sync.Once
	watcherCB.OnParticipantDisconnected = func(rp *lksdk.RemoteParticipant) {
		if rp.Identity() == "mover" {
			leftOnce.Do(func() { close(moverLeft) })
		}
	}
	watcherRTP := &rtpCounter{}
	watcherCB.ParticipantCallback.OnTrackSubscribed = watcherRTP.onTrack
	joinRoom(t, src, "watcher", watcherCB)
	waitUntil(t, 10*time.Second, "watcher hears the mover", func() bool { return watcherRTP.get("mover").Load() > 10 })

	// someone in the destination, publishing
	destRTP := &rtpCounter{}
	destCB := lksdk.NewRoomCallback()
	destCB.ParticipantCallback.OnTrackSubscribed = destRTP.onTrack
	resident := joinRoom(t, dest, "resident", destCB)
	publishMic(t, resident, "resident-mic")

	// permissions and validation
	same, sctx := destRoomClient(t, src, src)
	_, err := same.MoveParticipant(sctx, &livekit.MoveParticipantRequest{Room: src, Identity: "mover", DestinationRoom: src})
	require.Error(t, err)
	require.Equal(t, twirp.InvalidArgument, err.(twirp.Error).Code())
	wrong, wctx := destRoomClient(t, src, "elsewhere")
	_, err = wrong.MoveParticipant(wctx, &livekit.MoveParticipantRequest{Room: src, Identity: "mover", DestinationRoom: dest})
	require.Error(t, err)
	require.Equal(t, twirp.Unauthenticated, err.(twirp.Error).Code())
	_, err = api.MoveParticipant(ctx, &livekit.MoveParticipantRequest{Room: src, Identity: "nobody", DestinationRoom: dest})
	require.Error(t, err)
	require.Equal(t, twirp.NotFound, err.(twirp.Error).Code())

	_, err = api.MoveParticipant(ctx, &livekit.MoveParticipantRequest{Room: src, Identity: "mover", DestinationRoom: dest})
	require.NoError(t, err)
	waitFor(t, movedCh, 5*time.Second, "mover got no RoomMoved")
	m := moved.Load().([]string)
	require.Equal(t, dest, m[0])
	require.NotEmpty(t, m[1])
	tok, err := auth.ParseAPIToken(m[2])
	require.NoError(t, err)
	_, grants, err := tok.Verify(apiSecret)
	require.NoError(t, err)
	require.Equal(t, dest, grants.Video.Room, "the token is for the destination room")
	waitFor(t, moverLeft, 5*time.Second, "the source room did not see the mover leave")

	// media both ways in the destination
	waitUntil(t, 20*time.Second, "resident hears the mover", func() bool { return destRTP.get("mover").Load() > 25 })
	waitUntil(t, 20*time.Second, "mover hears the resident", func() bool { return moverRTP.get("resident").Load() > 25 })
	require.Equal(t, dest, mover.Name())

	rs := lksdk.NewRoomServiceClient(host, apiKey, apiSecret)
	require.Eventually(t, func() bool {
		a, err1 := rs.ListParticipants(context.Background(), &livekit.ListParticipantsRequest{Room: src})
		b, err2 := rs.ListParticipants(context.Background(), &livekit.ListParticipantsRequest{Room: dest})
		if err1 == nil && err2 == nil {
			t.Logf("src=%v dest=%v", identities(a.Participants), identities(b.Participants))
		} else {
			t.Logf("errors: %v %v", err1, err2)
		}
		return err1 == nil && err2 == nil &&
			!slices.Contains(identities(a.Participants), "mover") && slices.Contains(identities(b.Participants), "mover")
	}, 5*time.Second, 100*time.Millisecond)
}

// ForwardParticipant (LiveKit Cloud semantics): a mirror of the participant
// (same identity and tracks, kind detail FORWARDED) appears in the
// destination, follows the source, and leaves with it.
func TestForwardParticipant(t *testing.T) {
	src := fmt.Sprintf("fwd-src-%d", time.Now().UnixNano())
	dest := src + "-dest"
	if os.Getenv("E2E_SERVER") == "livekit" {
		api, ctx := destRoomClient(t, src, dest)
		joinRoom(t, src, "x", lksdk.NewRoomCallback())
		_, err := api.ForwardParticipant(ctx, &livekit.ForwardParticipantRequest{Room: src, Identity: "x", DestinationRoom: dest})
		t.Logf("livekit-server: %v", err)
		require.ErrorContains(t, err, "not implemented")
		return
	}
	here := endpoint{wsHost, host}
	runForward(t, here, here, src, dest)
}

type endpoint struct{ ws, http string }

// A simulcast VP8 publisher (three layers) looping e2e/io/.media/video.ivf
// (keyframe every second) on each layer.
func publishIVF(t *testing.T, r *lksdk.Room, name string) bool {
	path := filepath.Join("io", ".media", "video.ivf")
	if _, err := os.Stat(path); err != nil {
		return false
	}
	stop := make(chan struct{})
	t.Cleanup(func() { close(stop) })
	loop := func(track *lksdk.LocalTrack) {
		for {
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
			for {
				b, _, err := rd.ParseNextFrame()
				if err != nil {
					break
				}
				select {
				case <-stop:
					f.Close()
					return
				case <-time.After(frame):
				}
				_ = track.WriteSample(media.Sample{Data: b, Duration: frame}, nil)
			}
			f.Close()
		}
	}
	layers := []*livekit.VideoLayer{
		{Quality: livekit.VideoQuality_LOW, Width: 160, Height: 90},
		{Quality: livekit.VideoQuality_MEDIUM, Width: 320, Height: 180},
		{Quality: livekit.VideoQuality_HIGH, Width: 640, Height: 360},
	}
	var tracks []*lksdk.LocalTrack
	for _, l := range layers {
		track, err := lksdk.NewLocalTrack(webrtc.RTPCodecCapability{MimeType: webrtc.MimeTypeVP8, ClockRate: 90000}, lksdk.WithSimulcast("SC_"+name, l))
		require.NoError(t, err)
		track.OnBind(func() { go loop(track) })
		tracks = append(tracks, track)
	}
	_, err := r.LocalParticipant.PublishSimulcastTrack(tracks, &lksdk.TrackPublicationOptions{Name: name, VideoWidth: 640, VideoHeight: 360})
	require.NoError(t, err)
	return true
}

// Forward from room `src` (participants on srcN) to `dest` (on destN).
func runForward(t *testing.T, srcN, destN endpoint, src, dest string) {
	api, ctx := destRoomClientAt(t, srcN.http, src, dest)
	srcAPI := lksdk.NewRoomServiceClient(srcN.http, apiKey, apiSecret)
	destAPI := lksdk.NewRoomServiceClient(destN.http, apiKey, apiSecret)

	var srcSpeaking atomic.Bool
	srcCB := lksdk.NewRoomCallback()
	srcCB.OnActiveSpeakersChanged = func(ps []lksdk.Participant) {
		for _, p := range ps {
			if p.Identity() == "speaker" {
				srcSpeaking.Store(true)
			}
		}
	}
	joinRoomAt(t, srcN.ws, src, "listener", srcCB)
	// what the source participant receives from the destination room
	var backMu sync.Mutex
	var back []string
	speakerCB := lksdk.NewRoomCallback()
	speakerCB.ParticipantCallback.OnDataPacket = func(d lksdk.DataPacket, params lksdk.DataReceiveParams) {
		if u, ok := d.(*lksdk.UserDataPacket); ok {
			backMu.Lock()
			back = append(back, params.SenderIdentity+":"+string(u.Payload))
			backMu.Unlock()
		}
	}
	speaker := joinRoomAt(t, srcN.ws, src, "speaker", speakerCB)
	require.NoError(t, speaker.RegisterRpcMethod("hello", func(d lksdk.RpcInvocationData) (string, error) {
		return "speaker:" + d.CallerIdentity + ":" + d.Payload, nil
	}))
	loud := uint8(10)
	publishMicLevel(t, speaker, "speaker-mic", &loud)
	video := publishIVF(t, speaker, "speaker-cam")

	viewerRTP := &rtpCounter{}
	viewerCB := lksdk.NewRoomCallback()
	viewerCB.ParticipantCallback.OnTrackSubscribed = viewerRTP.onTrack
	var metaSeen atomic.Bool
	viewerCB.ParticipantCallback.OnMetadataChanged = func(_ string, p lksdk.Participant) {
		if p.Identity() == "speaker" && p.Metadata() == "on-stage" {
			metaSeen.Store(true)
		}
	}
	var speaking, gotData atomic.Bool
	viewerCB.OnActiveSpeakersChanged = func(ps []lksdk.Participant) {
		for _, p := range ps {
			if p.Identity() == "speaker" {
				speaking.Store(true)
			}
		}
	}
	viewerCB.ParticipantCallback.OnDataPacket = func(d lksdk.DataPacket, params lksdk.DataReceiveParams) {
		if u, ok := d.(*lksdk.UserDataPacket); ok && string(u.Payload) == "to-the-mirror" && params.SenderIdentity == "speaker" {
			gotData.Store(true)
		}
	}
	gone := make(chan struct{})
	var goneOnce sync.Once
	viewerCB.OnParticipantDisconnected = func(rp *lksdk.RemoteParticipant) {
		if rp.Identity() == "speaker" {
			goneOnce.Do(func() { close(gone) })
		}
	}
	viewer := joinRoomAt(t, destN.ws, dest, "viewer", viewerCB)

	same, sctx := destRoomClientAt(t, srcN.http, src, src)
	_, err := same.ForwardParticipant(sctx, &livekit.ForwardParticipantRequest{Room: src, Identity: "speaker", DestinationRoom: src})
	require.Error(t, err)
	require.Equal(t, twirp.InvalidArgument, err.(twirp.Error).Code())
	_, err = api.ForwardParticipant(ctx, &livekit.ForwardParticipantRequest{Room: src, Identity: "speaker", DestinationRoom: dest})
	require.NoError(t, err)

	waitUntil(t, 20*time.Second, "the destination hears the forwarded speaker", func() bool {
		return viewerRTP.get("speaker/audio").Load() > 25
	})
	if video {
		waitUntil(t, 20*time.Second, "the destination sees the forwarded camera", func() bool {
			return viewerRTP.get("speaker/video").Load() > 30
		})
		// switch the viewer to the low layer: media keeps coming
		rp := viewer.GetParticipantByIdentity("speaker")
		require.NotNil(t, rp)
		for _, pub := range rp.TrackPublications() {
			if rpub, ok := pub.(*lksdk.RemoteTrackPublication); ok && pub.Kind() == lksdk.TrackKindVideo {
				rpub.SetVideoQuality(livekit.VideoQuality_LOW)
			}
		}
		n := viewerRTP.get("speaker/video").Load()
		waitUntil(t, 10*time.Second, "video after switching to the low layer", func() bool {
			return viewerRTP.get("speaker/video").Load() > n+30
		})
	}
	p, err := destAPI.GetParticipant(context.Background(), &livekit.RoomParticipantIdentity{Room: dest, Identity: "speaker"})
	require.NoError(t, err)
	require.Contains(t, p.KindDetails, livekit.ParticipantInfo_FORWARDED)
	if video {
		require.Len(t, p.Tracks, 2)
	} else {
		require.Len(t, p.Tracks, 1)
	}
	require.Equal(t, speaker.LocalParticipant.SID(), p.Sid)
	// the source is still in its room
	ps, err := srcAPI.ListParticipants(context.Background(), &livekit.ListParticipantsRequest{Room: src})
	require.NoError(t, err)
	require.ElementsMatch(t, []string{"listener", "speaker"}, identities(ps.Participants))

	// the source's data and speaking reach the destination
	waitUntil(t, 10*time.Second, "the source room sees the speaker speaking", srcSpeaking.Load)
	waitUntil(t, 10*time.Second, "the destination sees the forwarded speaker speaking", speaking.Load)
	require.NoError(t, speaker.LocalParticipant.PublishDataPacket(lksdk.UserData([]byte("to-the-mirror")), lksdk.WithDataPublishReliable(true)))
	waitUntil(t, 5*time.Second, "the source's data reaches the destination", gotData.Load)

	// the destination talks back to the forwarded participant: data
	// addressed to it reaches the source, room broadcasts stay in the room
	require.NoError(t, viewer.LocalParticipant.PublishDataPacket(lksdk.UserData([]byte("broadcast")), lksdk.WithDataPublishReliable(true)))
	require.NoError(t, viewer.LocalParticipant.PublishDataPacket(lksdk.UserData([]byte("to-the-source")),
		lksdk.WithDataPublishReliable(true), lksdk.WithDataPublishDestination([]string{"speaker"})))
	waitUntil(t, 5*time.Second, "data addressed to the mirror reaches the source", func() bool {
		backMu.Lock()
		defer backMu.Unlock()
		return slices.Contains(back, "viewer:to-the-source")
	})
	backMu.Lock()
	require.NotContains(t, back, "viewer:broadcast", "the destination's broadcasts stay there")
	backMu.Unlock()
	// RPC both ways between the rooms
	res, err := viewer.LocalParticipant.PerformRpc(lksdk.PerformRpcParams{DestinationIdentity: "speaker", Method: "hello", Payload: "x"})
	require.NoError(t, err)
	require.Equal(t, "speaker:viewer:x", *res)
	require.NoError(t, viewer.RegisterRpcMethod("ping", func(d lksdk.RpcInvocationData) (string, error) {
		return "viewer:" + d.CallerIdentity + ":" + d.Payload, nil
	}))
	res, err = speaker.LocalParticipant.PerformRpc(lksdk.PerformRpcParams{DestinationIdentity: "viewer", Method: "ping", Payload: "y"})
	require.NoError(t, err)
	require.Equal(t, "viewer:speaker:y", *res)
	// the server API's RPC to the mirror runs against the source
	rpcCli := livekit.NewRoomServiceProtobufClient(destN.http, http.DefaultClient)
	tok, err := auth.NewAccessToken(apiKey, apiSecret).SetVideoGrant(&auth.VideoGrant{RoomAdmin: true, Room: dest}).ToJWT()
	require.NoError(t, err)
	hdr := http.Header{}
	hdr.Set("Authorization", "Bearer "+tok)
	rctx, err := twirp.WithHTTPRequestHeaders(context.Background(), hdr)
	require.NoError(t, err)
	apiRes, err := rpcCli.PerformRpc(rctx, &livekit.PerformRpcRequest{Room: dest, DestinationIdentity: "speaker", Method: "hello", Payload: "z"})
	require.NoError(t, err)
	require.True(t, strings.HasPrefix(apiRes.Payload, "speaker:") && strings.HasSuffix(apiRes.Payload, ":z"), apiRes.Payload)

	// changes of the source are mirrored
	_, err = srcAPI.UpdateParticipant(context.Background(), &livekit.UpdateParticipantRequest{Room: src, Identity: "speaker", Metadata: "on-stage"})
	require.NoError(t, err)
	waitUntil(t, 5*time.Second, "the mirror's metadata follows the source", metaSeen.Load)

	// removing the mirror ends the forward; forwarding again works
	_, err = destAPI.RemoveParticipant(context.Background(), &livekit.RoomParticipantIdentity{Room: dest, Identity: "speaker"})
	require.NoError(t, err)
	waitFor(t, gone, 5*time.Second, "the mirror did not leave")
	require.Nil(t, viewer.GetParticipantByIdentity("speaker"))
	before := viewerRTP.get("speaker/audio").Load()
	_, err = api.ForwardParticipant(ctx, &livekit.ForwardParticipantRequest{Room: src, Identity: "speaker", DestinationRoom: dest})
	require.NoError(t, err)
	waitUntil(t, 10*time.Second, "the mirror is back, with media", func() bool {
		return viewer.GetParticipantByIdentity("speaker") != nil && viewerRTP.get("speaker/audio").Load() > before+25
	})

	// the source leaving takes the mirror along
	speaker.Disconnect()
	waitUntil(t, 10*time.Second, "the mirror left with its source", func() bool {
		res, err := destAPI.ListParticipants(context.Background(), &livekit.ListParticipantsRequest{Room: dest})
		return err == nil && !slices.Contains(identities(res.Participants), "speaker")
	})
}

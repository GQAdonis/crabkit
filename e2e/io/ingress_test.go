package io

import (
	"bytes"
	"context"
	"fmt"
	"io"
	"net"
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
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

// A subscriber that counts media packets per published track source.
type watcher struct {
	room   *lksdk.Room
	video  atomic.Int64
	audio  atomic.Int64
	joined chan *lksdk.RemoteParticipant
}

func watch(t *testing.T, room string) *watcher {
	w := &watcher{joined: make(chan *lksdk.RemoteParticipant, 4)}
	cb := lksdk.NewRoomCallback()
	cb.OnParticipantConnected = func(p *lksdk.RemoteParticipant) { w.joined <- p }
	cb.ParticipantCallback.OnTrackSubscribed = func(track *webrtc.TrackRemote, _ *lksdk.RemoteTrackPublication, _ *lksdk.RemoteParticipant) {
		ctr := &w.audio
		if track.Kind() == webrtc.RTPCodecTypeVideo {
			ctr = &w.video
		}
		go func() {
			for {
				if _, _, err := track.ReadRTP(); err != nil {
					return
				}
				ctr.Add(1)
			}
		}()
	}
	r, err := lksdk.ConnectToRoom(wsHost, lksdk.ConnectInfo{
		APIKey: apiKey, APISecret: apiSecret, RoomName: room, ParticipantIdentity: "viewer",
	}, cb)
	require.NoError(t, err)
	t.Cleanup(r.Disconnect)
	w.room = r
	return w
}

func (w *watcher) waitIngressParticipant(t *testing.T, identity string) *lksdk.RemoteParticipant {
	var p *lksdk.RemoteParticipant
	waitFor(t, 60*time.Second, "ingress participant "+identity, func() bool {
		p = w.room.GetParticipantByIdentity(identity)
		return p != nil && len(p.TrackPublications()) >= 2
	})
	require.Equal(t, livekit.ParticipantInfo_INGRESS, livekit.ParticipantInfo_Kind(p.Kind()))
	return p
}

func waitState(t *testing.T, ic *lksdk.IngressClient, id string, want livekit.IngressState_Status) *livekit.IngressInfo {
	var last *livekit.IngressInfo
	waitFor(t, 60*time.Second, fmt.Sprintf("ingress %s %s", id, want), func() bool {
		res, err := ic.ListIngress(context.Background(), &livekit.ListIngressRequest{IngressId: id})
		if err != nil || len(res.Items) != 1 {
			return false
		}
		last = res.Items[0]
		return last.State.GetStatus() == want
	})
	return last
}

func TestIngressRTMP(t *testing.T) {
	requireService(t, "ingress")
	media := os.Getenv("MEDIA_DIR")
	hooks := startHooks(t)
	ctx := context.Background()
	ic := lksdk.NewIngressClient(host, apiKey, apiSecret)
	room := fmt.Sprintf("rtmp-%d", time.Now().UnixNano())

	requireUnauthenticated(t, "/twirp/livekit.Ingress/ListIngress", &auth.VideoGrant{RoomRecord: true})

	info, err := ic.CreateIngress(ctx, &livekit.CreateIngressRequest{
		InputType: livekit.IngressInput_RTMP_INPUT, Name: "obs", RoomName: room,
		ParticipantIdentity: "streamer", ParticipantName: "Streamer",
	})
	require.NoError(t, err)
	require.NotEmpty(t, info.StreamKey)
	require.Equal(t, "rtmp://127.0.0.1:1935/x", info.Url)
	require.True(t, info.Reusable)
	require.True(t, info.GetEnableTranscoding())
	require.Equal(t, livekit.IngressState_ENDPOINT_INACTIVE, info.State.GetStatus())

	list, err := ic.ListIngress(ctx, &livekit.ListIngressRequest{RoomName: room})
	require.NoError(t, err)
	require.Len(t, list.Items, 1)
	require.Equal(t, info.IngressId, list.Items[0].IngressId)

	w := watch(t, room)
	ff := exec.Command("ffmpeg", "-loglevel", "error", "-re", "-stream_loop", "-1",
		"-i", filepath.Join(media, "av.flv"), "-c", "copy", "-f", "flv", info.Url+"/"+info.StreamKey)
	require.NoError(t, ff.Start())
	t.Cleanup(func() { _ = ff.Process.Kill(); _ = ff.Wait() })

	w.waitIngressParticipant(t, "streamer")
	waitFor(t, 30*time.Second, "ingress media", func() bool { return w.video.Load() > 50 && w.audio.Load() > 50 })
	waitState(t, ic, info.IngressId, livekit.IngressState_ENDPOINT_PUBLISHING)
	hooks.wait(t, 10*time.Second, "ingress_started", func(e *livekit.WebhookEvent) bool {
		return e.Event == "ingress_started" && e.IngressInfo.GetIngressId() == info.IngressId && e.GetRoom().GetName() == room
	})

	// update while publishing reaches the worker; the info is stored
	up, err := ic.UpdateIngress(ctx, &livekit.UpdateIngressRequest{IngressId: info.IngressId, Name: "obs-2"})
	require.NoError(t, err)
	require.Equal(t, "obs-2", up.Name)

	// delete stops the session: the participant leaves
	del, err := ic.DeleteIngress(ctx, &livekit.DeleteIngressRequest{IngressId: info.IngressId})
	require.NoError(t, err)
	require.Equal(t, livekit.IngressState_ENDPOINT_INACTIVE, del.State.GetStatus())
	waitFor(t, 30*time.Second, "ingress participant gone", func() bool {
		return w.room.GetParticipantByIdentity("streamer") == nil
	})
	hooks.wait(t, 20*time.Second, "ingress_ended", func(e *livekit.WebhookEvent) bool {
		return e.Event == "ingress_ended" && e.IngressInfo.GetIngressId() == info.IngressId
	})
	_, err = ic.ListIngress(ctx, &livekit.ListIngressRequest{IngressId: info.IngressId})
	var te twirp.Error
	require.ErrorAs(t, err, &te)
	require.Equal(t, twirp.NotFound, te.Code())
}

// WHIP without transcoding: a pion client publishes VP8 + Opus.
func TestIngressWHIP(t *testing.T) {
	requireService(t, "ingress")
	mediaDir := os.Getenv("MEDIA_DIR")
	ctx := context.Background()
	ic := lksdk.NewIngressClient(host, apiKey, apiSecret)
	room := fmt.Sprintf("whip-%d", time.Now().UnixNano())
	info, err := ic.CreateIngress(ctx, &livekit.CreateIngressRequest{
		InputType: livekit.IngressInput_WHIP_INPUT, Name: "whip", RoomName: room, ParticipantIdentity: "whipper",
	})
	require.NoError(t, err)
	require.False(t, info.GetEnableTranscoding(), "WHIP defaults to no transcoding")
	require.True(t, info.BypassTranscoding)

	w := watch(t, room)
	pc, err := webrtc.NewPeerConnection(webrtc.Configuration{})
	require.NoError(t, err)
	t.Cleanup(func() { pc.Close() })
	vt, err := webrtc.NewTrackLocalStaticSample(webrtc.RTPCodecCapability{MimeType: webrtc.MimeTypeVP8}, "video", "whip")
	require.NoError(t, err)
	at, err := webrtc.NewTrackLocalStaticSample(webrtc.RTPCodecCapability{MimeType: webrtc.MimeTypeOpus, ClockRate: 48000, Channels: 2}, "audio", "whip")
	require.NoError(t, err)
	_, err = pc.AddTransceiverFromTrack(vt, webrtc.RTPTransceiverInit{Direction: webrtc.RTPTransceiverDirectionSendonly})
	require.NoError(t, err)
	_, err = pc.AddTransceiverFromTrack(at, webrtc.RTPTransceiverInit{Direction: webrtc.RTPTransceiverDirectionSendonly})
	require.NoError(t, err)
	offer, err := pc.CreateOffer(nil)
	require.NoError(t, err)
	gathered := webrtc.GatheringCompletePromise(pc)
	require.NoError(t, pc.SetLocalDescription(offer))
	<-gathered
	res, err := http.Post(info.Url+"/"+info.StreamKey, "application/sdp", bytes.NewReader([]byte(pc.LocalDescription().SDP)))
	require.NoError(t, err)
	answer, _ := io.ReadAll(res.Body)
	res.Body.Close()
	require.Equal(t, 201, res.StatusCode, string(answer))
	require.NoError(t, pc.SetRemoteDescription(webrtc.SessionDescription{Type: webrtc.SDPTypeAnswer, SDP: string(answer)}))

	sctx, cancel := context.WithCancel(ctx)
	t.Cleanup(cancel)
	go loopIVFStatic(sctx, vt, filepath.Join(mediaDir, "video.ivf"))
	go loopOggStatic(sctx, at, filepath.Join(mediaDir, "audio.ogg"))

	w.waitIngressParticipant(t, "whipper")
	waitFor(t, 30*time.Second, "whip media", func() bool { return w.video.Load() > 50 && w.audio.Load() > 50 })
	waitState(t, ic, info.IngressId, livekit.IngressState_ENDPOINT_PUBLISHING)
	_, err = ic.DeleteIngress(ctx, &livekit.DeleteIngressRequest{IngressId: info.IngressId})
	require.NoError(t, err)
}

// URL pull: the server picks an ingress worker (StartIngress) which records
// the ingress itself and pulls from an HTTP URL.
func TestIngressURL(t *testing.T) {
	requireService(t, "ingress")
	mediaDir := os.Getenv("MEDIA_DIR")
	ctx := context.Background()
	ic := lksdk.NewIngressClient(host, apiKey, apiSecret)
	room := fmt.Sprintf("url-%d", time.Now().UnixNano())
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	require.NoError(t, err)
	srv := &http.Server{Handler: http.FileServer(http.Dir(mediaDir))}
	go srv.Serve(ln)
	t.Cleanup(func() { srv.Close() })

	// invalid schemes are rejected before any worker is asked
	_, err = ic.CreateIngress(ctx, &livekit.CreateIngressRequest{InputType: livekit.IngressInput_URL_INPUT, Url: "ftp://x/y", RoomName: room, ParticipantIdentity: "p"})
	var te twirp.Error
	require.ErrorAs(t, err, &te)
	require.Equal(t, twirp.InvalidArgument, te.Code(), te.Msg())

	w := watch(t, room)
	info, err := ic.CreateIngress(ctx, &livekit.CreateIngressRequest{
		InputType: livekit.IngressInput_URL_INPUT, Name: "pull", RoomName: room, ParticipantIdentity: "puller",
		Url: "http://" + ln.Addr().String() + "/av.mp4",
	})
	require.NoError(t, err)
	require.False(t, info.Reusable)
	w.waitIngressParticipant(t, "puller")
	waitFor(t, 30*time.Second, "url media", func() bool { return w.video.Load() > 50 && w.audio.Load() > 20 })
	_, err = ic.DeleteIngress(ctx, &livekit.DeleteIngressRequest{IngressId: info.IngressId})
	require.NoError(t, err)
}

func loopIVFStatic(ctx context.Context, track *webrtc.TrackLocalStaticSample, path string) {
	s := &sampleWriter{track}
	loopIVF(ctx, s, path)
}

func loopOggStatic(ctx context.Context, track *webrtc.TrackLocalStaticSample, path string) {
	s := &sampleWriter{track}
	loopOgg(ctx, s, path)
}

type sampleWriter struct {
	t *webrtc.TrackLocalStaticSample
}

func (s *sampleWriter) WriteSample(m media.Sample, _ *lksdk.SampleWriteOptions) error {
	return s.t.WriteSample(m)
}

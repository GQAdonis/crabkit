package e2e

import (
	"bytes"
	"context"
	"fmt"
	"io"
	"net/http"
	"os"
	"regexp"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/livekit/protocol/auth"
	lksdk "github.com/livekit/server-sdk-go/v2"
	"github.com/pion/webrtc/v4"
	"github.com/pion/webrtc/v4/pkg/media"
	"github.com/stretchr/testify/require"
)

func whipRequest(t *testing.T, method, url, token, ctype string, body string, hdr map[string]string) (*http.Response, string) {
	req, err := http.NewRequest(method, url, strings.NewReader(body))
	require.NoError(t, err)
	req.Header.Set("Authorization", "Bearer "+token)
	if ctype != "" {
		req.Header.Set("Content-Type", ctype)
	}
	for k, v := range hdr {
		req.Header.Set(k, v)
	}
	res, err := http.DefaultClient.Do(req)
	require.NoError(t, err)
	b, _ := io.ReadAll(res.Body)
	res.Body.Close()
	return res, string(b)
}

func sdpAttr(sdp, key string) string {
	m := regexp.MustCompile(`(?m)^a=` + key + `:(.*?)\r?$`).FindStringSubmatch(sdp)
	if m == nil {
		return ""
	}
	return m[1]
}

func sdpCandidates(sdp string) []string {
	var out []string
	for _, m := range regexp.MustCompile(`(?m)^a=(candidate:.*?)\r?$`).FindAllStringSubmatch(sdp, -1) {
		out = append(out, m[1])
	}
	return out
}

// LiveKit's native WHIP endpoint: publish, subscribe to well-known tracks,
// trickle, ICE restart, delete.
func TestWHIP(t *testing.T) {
	room := fmt.Sprintf("whip-%d", time.Now().UnixNano())
	// livekit-server keeps the client's old credentials as the remote
	// description and media does not resume after its restart, so only the
	// restart response is compared there
	runWHIP(t, wsHost, host, room, os.Getenv("E2E_SERVER") == "livekit")
}

// runWHIP: participants connect to wsURL, WHIP requests go to whipURL;
// `restartOnly` stops after checking the ICE restart response.
func runWHIP(t *testing.T, wsURL, whipURL, room string, restartOnly bool) {
	host := whipURL
	wsHost := wsURL
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()

	// a publisher whose mic the WHIP client asks for
	pub, err := lksdk.ConnectToRoom(wsHost, lksdk.ConnectInfo{APIKey: apiKey, APISecret: apiSecret, RoomName: room, ParticipantIdentity: "pub"}, lksdk.NewRoomCallback())
	require.NoError(t, err)
	defer pub.Disconnect()
	mic, err := lksdk.NewLocalSampleTrack(webrtc.RTPCodecCapability{MimeType: webrtc.MimeTypeOpus, ClockRate: 48000, Channels: 2})
	require.NoError(t, err)
	go func() {
		for ctx.Err() == nil {
			_ = mic.WriteSample(media.Sample{Data: []byte{0xf8, 0xff, 0xfe}, Duration: 20 * time.Millisecond}, nil)
			time.Sleep(20 * time.Millisecond)
		}
	}()
	_, err = pub.LocalParticipant.PublishTrack(mic, &lksdk.TrackPublicationOptions{Name: "mic"})
	require.NoError(t, err)

	// a viewer for what the WHIP client publishes
	var viewed atomic.Int64
	cb := lksdk.NewRoomCallback()
	cb.ParticipantCallback.OnTrackSubscribed = func(tr *webrtc.TrackRemote, _ *lksdk.RemoteTrackPublication, rp *lksdk.RemoteParticipant) {
		if rp.Identity() != "whip-client" {
			return
		}
		go func() {
			for {
				if _, _, err := tr.ReadRTP(); err != nil {
					return
				}
				viewed.Add(1)
			}
		}()
	}
	viewer, err := lksdk.ConnectToRoom(wsHost, lksdk.ConnectInfo{APIKey: apiKey, APISecret: apiSecret, RoomName: room, ParticipantIdentity: "viewer"}, cb)
	require.NoError(t, err)
	defer viewer.Disconnect()

	tok, err := auth.NewAccessToken(apiKey, apiSecret).SetIdentity("whip-client").
		SetVideoGrant(&auth.VideoGrant{RoomJoin: true, Room: room}).ToJWT()
	require.NoError(t, err)

	pc, err := webrtc.NewPeerConnection(webrtc.Configuration{})
	require.NoError(t, err)
	defer pc.Close()
	send, err := webrtc.NewTrackLocalStaticSample(webrtc.RTPCodecCapability{MimeType: webrtc.MimeTypeOpus, ClockRate: 48000, Channels: 2}, "audio", "whip")
	require.NoError(t, err)
	_, err = pc.AddTransceiverFromTrack(send, webrtc.RTPTransceiverInit{Direction: webrtc.RTPTransceiverDirectionSendonly})
	require.NoError(t, err)
	_, err = pc.AddTransceiverFromKind(webrtc.RTPCodecTypeAudio, webrtc.RTPTransceiverInit{Direction: webrtc.RTPTransceiverDirectionRecvonly})
	require.NoError(t, err)
	var heard atomic.Int64
	pc.OnTrack(func(tr *webrtc.TrackRemote, _ *webrtc.RTPReceiver) {
		go func() {
			for {
				if _, _, err := tr.ReadRTP(); err != nil {
					return
				}
				heard.Add(1)
			}
		}()
	})
	go func() {
		for ctx.Err() == nil {
			_ = send.WriteSample(media.Sample{Data: []byte{0xf8, 0xff, 0xfe}, Duration: 20 * time.Millisecond})
			time.Sleep(20 * time.Millisecond)
		}
	}()
	offer, err := pc.CreateOffer(nil)
	require.NoError(t, err)
	gathered := webrtc.GatheringCompletePromise(pc)
	require.NoError(t, pc.SetLocalDescription(offer))
	<-gathered
	local := pc.LocalDescription().SDP

	// malformed client info
	res, body := whipRequest(t, "POST", host+"/whip/v1", tok, "application/sdp", local, map[string]string{"X-LiveKit-ClientInfo": "{"})
	require.Equal(t, 400, res.StatusCode, body)
	// wrong content type
	res, body = whipRequest(t, "POST", host+"/whip/v1", tok, "text/plain", local, nil)
	require.Equal(t, 400, res.StatusCode, body)

	res, answer := whipRequest(t, "POST", host+"/whip/v1", tok, "application/sdp", local,
		map[string]string{"X-LiveKit-ClientInfo": `{"subscribedParticipantTrackNames":{"pub":["mic"]}}`})
	require.Equal(t, 201, res.StatusCode, answer)
	require.Equal(t, "application/sdp", res.Header.Get("Content-Type"))
	location := res.Header.Get("Location")
	require.True(t, strings.HasPrefix(location, "/whip/v1/PA_"), location)
	etag := res.Header.Get("ETag")
	require.Equal(t, sdpAttr(answer, "ice-ufrag"), etag)
	require.NoError(t, pc.SetRemoteDescription(webrtc.SessionDescription{Type: webrtc.SDPTypeAnswer, SDP: answer}))

	waitUntil(t, 20*time.Second, "WHIP media at the viewer and subscribed media at the WHIP client", func() bool {
		return viewed.Load() > 25 && heard.Load() > 25
	})
	p := viewer.GetParticipantByIdentity("whip-client")
	require.NotNil(t, p)
	require.Equal(t, "synthesized-microphone", p.TrackPublications()[0].Name())

	frag := func(ufrag, pwd, mid string, cands []string, end bool) string {
		s := "a=ice-ufrag:" + ufrag + "\r\na=ice-pwd:" + pwd + "\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:" + mid + "\r\n"
		for _, c := range cands {
			s += "a=" + c + "\r\n"
		}
		if end {
			s += "a=end-of-candidates\r\n"
		}
		return s
	}
	ufrag, pwd := sdpAttr(local, "ice-ufrag"), sdpAttr(local, "ice-pwd")
	cands := sdpCandidates(local)
	url := host + location
	// trickle: wrong ICE session, wrong mid, wrong credentials, good
	res, body = whipRequest(t, "PATCH", url, tok, "application/trickle-ice-sdpfrag", frag(ufrag, pwd, "0", cands, false), map[string]string{"If-Match": "nope"})
	require.Equal(t, 500, res.StatusCode, body)
	res, body = whipRequest(t, "PATCH", url, tok, "application/trickle-ice-sdpfrag", frag(ufrag, pwd, "7", cands, false), map[string]string{"If-Match": etag})
	require.Equal(t, 400, res.StatusCode, body)
	res, body = whipRequest(t, "PATCH", url, tok, "application/trickle-ice-sdpfrag", frag("x", "y", "0", cands, false), map[string]string{"If-Match": etag})
	require.Equal(t, 400, res.StatusCode, body)
	res, body = whipRequest(t, "PATCH", url, tok, "application/trickle-ice-sdpfrag", frag(ufrag, pwd, "0", cands, false), map[string]string{"If-Match": etag})
	require.Equal(t, 204, res.StatusCode, body)
	res, body = whipRequest(t, "PATCH", url, tok, "application/trickle-ice-sdpfrag", frag(ufrag, pwd, "0", cands, false), nil)
	require.Equal(t, 428, res.StatusCode, body)

	// ICE restart: new client credentials in, new server credentials out
	restart, err := pc.CreateOffer(&webrtc.OfferOptions{ICERestart: true})
	require.NoError(t, err)
	gathered = webrtc.GatheringCompletePromise(pc)
	require.NoError(t, pc.SetLocalDescription(restart))
	<-gathered
	local2 := pc.LocalDescription().SDP
	res, frag2 := whipRequest(t, "PATCH", url, tok, "application/trickle-ice-sdpfrag",
		frag(sdpAttr(local2, "ice-ufrag"), sdpAttr(local2, "ice-pwd"), "0", sdpCandidates(local2), true), map[string]string{"If-Match": "*"})
	require.Equal(t, 200, res.StatusCode, frag2)
	etag2 := res.Header.Get("ETag")
	newUfrag, newPwd := sdpAttr(frag2, "ice-ufrag"), sdpAttr(frag2, "ice-pwd")
	require.NotEmpty(t, newUfrag)
	require.Equal(t, newUfrag, etag2, "the ETag names the server's ICE session")
	require.NotEmpty(t, sdpCandidates(frag2))
	require.Contains(t, frag2, "a=mid:0\r\n")
	// delete: the participant leaves; deleting again is fine
	deleteSession := func() {
		res, body := whipRequest(t, "DELETE", url, tok, "", "", nil)
		require.Equal(t, 200, res.StatusCode, body)
		waitUntil(t, 10*time.Second, "WHIP participant gone", func() bool { return viewer.GetParticipantByIdentity("whip-client") == nil })
		// livekit-server serves a WHIP session's topic only while it exists
		res, body = whipRequest(t, "DELETE", url, tok, "", "", nil)
		require.Equal(t, 404, res.StatusCode, body)
		require.Contains(t, body, "no response from servers")
	}
	if restartOnly {
		t.Log("livekit-server: skipping the checks after the ICE restart")
		deleteSession()
		return
	}
	// trickling continues with the client's new credentials
	res, body = whipRequest(t, "PATCH", url, tok, "application/trickle-ice-sdpfrag",
		frag(sdpAttr(local2, "ice-ufrag"), sdpAttr(local2, "ice-pwd"), "0", nil, true), map[string]string{"If-Match": etag2})
	require.Equal(t, 204, res.StatusCode, body)

	// apply the server's new credentials and candidates to the answer
	ans2 := regexp.MustCompile(`(?m)^a=ice-ufrag:.*$`).ReplaceAllString(answer, "a=ice-ufrag:"+newUfrag+"\r")
	ans2 = regexp.MustCompile(`(?m)^a=ice-pwd:.*$`).ReplaceAllString(ans2, "a=ice-pwd:"+newPwd+"\r")
	ans2 = regexp.MustCompile(`(?m)^a=(candidate:.*|end-of-candidates)\r?\n`).ReplaceAllString(ans2, "")
	var extra bytes.Buffer
	for _, c := range sdpCandidates(frag2) {
		extra.WriteString("a=" + c + "\r\n")
	}
	ans2 = strings.Replace(ans2, "a=mid:0\r\n", "a=mid:0\r\n"+extra.String(), 1)
	require.NoError(t, pc.SetRemoteDescription(webrtc.SessionDescription{Type: webrtc.SDPTypeAnswer, SDP: ans2}))
	before := viewed.Load()
	waitUntil(t, 20*time.Second, "media after the ICE restart", func() bool {
		return pc.ICEConnectionState() == webrtc.ICEConnectionStateConnected && viewed.Load() > before+25
	})

	deleteSession()
}

func waitUntil(t *testing.T, d time.Duration, what string, cond func() bool) {
	deadline := time.Now().Add(d)
	for time.Now().Before(deadline) {
		if cond() {
			return
		}
		time.Sleep(100 * time.Millisecond)
	}
	t.Fatalf("timed out waiting for %s", what)
}

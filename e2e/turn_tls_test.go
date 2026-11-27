package e2e

import (
	"crypto/sha256"
	"crypto/tls"
	"encoding/base64"
	"fmt"
	"net"
	"os"
	"testing"
	"time"

	"github.com/pion/turn/v5"
	"github.com/stretchr/testify/require"
)

// TURN over TLS (stream framing): binding, allocation and the relay policy,
// using crabkit's stateless credentials (see e2e/run-turn.sh).
func TestTURNOverTLS(t *testing.T) {
	addr := os.Getenv("TURN_TLS_ADDR")
	if addr == "" {
		t.Skip("TURN_TLS_ADDR not set")
	}
	expiry := time.Now().Add(5 * time.Minute).Unix()
	identity := "tls-probe"
	username := base64.RawURLEncoding.EncodeToString([]byte(fmt.Sprintf("%s|%s|%d", apiKey, identity, expiry)))
	sum := sha256.Sum256([]byte(fmt.Sprintf("%s|%s|%d", apiSecret, identity, expiry)))
	password := base64.RawURLEncoding.EncodeToString(sum[:])

	conn, err := tls.Dial("tcp", addr, &tls.Config{InsecureSkipVerify: true}) //nolint:gosec // self-signed test cert
	require.NoError(t, err)
	defer conn.Close()
	c, err := turn.NewClient(&turn.ClientConfig{
		STUNServerAddr: addr,
		TURNServerAddr: addr,
		Conn:           turn.NewSTUNConn(conn),
		Username:       username,
		Password:       password,
		Realm:          "livekit",
	})
	require.NoError(t, err)
	defer c.Close()
	require.NoError(t, c.Listen())

	mapped, err := c.SendBindingRequest()
	require.NoError(t, err)
	t.Logf("mapped %s", mapped)

	relay, err := c.Allocate()
	require.NoError(t, err)
	defer relay.Close()
	t.Logf("relayed %s", relay.LocalAddr())

	// this node's media socket is a permitted peer, anything else is not
	sfu := &net.UDPAddr{IP: net.IPv4(127, 0, 0, 1), Port: 7882}
	_, err = relay.WriteTo([]byte("probe"), sfu)
	require.NoError(t, err)
	_, err = relay.WriteTo([]byte("probe"), &net.UDPAddr{IP: net.IPv4(8, 8, 8, 8), Port: 53})
	require.Error(t, err)

	// wrong password is refused
	conn2, err := tls.Dial("tcp", addr, &tls.Config{InsecureSkipVerify: true}) //nolint:gosec // self-signed test cert
	require.NoError(t, err)
	defer conn2.Close()
	bad, err := turn.NewClient(&turn.ClientConfig{
		STUNServerAddr: addr, TURNServerAddr: addr, Conn: turn.NewSTUNConn(conn2),
		Username: username, Password: "wrong", Realm: "livekit",
	})
	require.NoError(t, err)
	defer bad.Close()
	require.NoError(t, bad.Listen())
	_, err = bad.Allocate()
	require.Error(t, err)
}

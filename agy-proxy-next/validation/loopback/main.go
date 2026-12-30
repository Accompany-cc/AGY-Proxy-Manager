// Single-use Windows test fixture. No shell, external network, or user SSH files.
package main

import (
	"bytes"
	"crypto/ed25519"
	"crypto/rand"
	"encoding/binary"
	"encoding/json"
	"encoding/pem"
	"fmt"
	"golang.org/x/crypto/ssh"
	"io"
	"log"
	"net"
	"os"
	"path/filepath"
	"time"
)

func check(err error) {
	if err != nil {
		log.Fatal(err)
	}
}
func listen() *net.TCPListener {
	l, err := net.ListenTCP("tcp4", &net.TCPAddr{IP: net.IPv4(127, 0, 0, 1)})
	check(err)
	return l
}
func port(l *net.TCPListener) int { return l.Addr().(*net.TCPAddr).Port }
func write(path string, data []byte) {
	f, err := os.OpenFile(path, os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0600)
	check(err)
	_, err = f.Write(data)
	check(err)
	check(f.Close())
}
func event(data map[string]any) {
	data["utc"] = time.Now().UTC().Format(time.RFC3339Nano)
	b, err := json.Marshal(data)
	check(err)
	fmt.Println(string(b))
}

func main() {
	time.AfterFunc(4*time.Minute, func() { log.Fatal("test deadline") })
	home, err := os.Getwd()
	check(err)
	dir := filepath.Join(home, ".ssh")
	check(os.Mkdir(dir, 0700))
	dir = filepath.ToSlash(dir)
	server, reverse, echo := listen(), listen(), listen()
	_, host, err := ed25519.GenerateKey(rand.Reader)
	check(err)
	signer, err := ssh.NewSignerFromKey(host)
	check(err)
	_, client, err := ed25519.GenerateKey(rand.Reader)
	check(err)
	pub, err := ssh.NewPublicKey(client.Public())
	check(err)
	key, err := ssh.MarshalPrivateKey(client, "tray-poc-only")
	check(err)
	write(dir+"/id", pem.EncodeToMemory(key))
	write(dir+"/known", []byte(fmt.Sprintf("[127.0.0.1]:%d %s", port(server), ssh.MarshalAuthorizedKey(signer.PublicKey()))))
	write(dir+"/config", []byte(fmt.Sprintf(`Host 127.0.0.1
    BatchMode yes
    StrictHostKeyChecking yes
    UserKnownHostsFile "%s/known"
    GlobalKnownHostsFile none
    UpdateHostKeys no
    IdentityAgent none
    IdentitiesOnly yes
    IdentityFile "%s/id"
    PreferredAuthentications publickey
    ExitOnForwardFailure yes
    ForwardAgent no
    ForwardX11 no
    ConnectTimeout 5
`, dir, dir)))
	cfg := &ssh.ServerConfig{PublicKeyCallback: func(c ssh.ConnMetadata, k ssh.PublicKey) (*ssh.Permissions, error) {
		if c.User() != "poc" || !bytes.Equal(k.Marshal(), pub.Marshal()) {
			return nil, fmt.Errorf("fixture identity mismatch")
		}
		return nil, nil
	}}
	cfg.AddHostKey(signer)
	event(map[string]any{"server": port(server), "reverse": port(reverse), "echo": port(echo)})
	sock, err := server.Accept()
	check(err)
	server.Close()
	conn, channels, requests, err := ssh.NewServerConn(sock, cfg)
	check(err)
	defer conn.Close()
	go func() {
		for {
			c, err := echo.Accept()
			check(err)
			go func() {
				defer c.Close()
				n, err := io.Copy(c, c)
				check(err)
				if n == 0 {
					event(map[string]any{"probe": "forwarded"})
				}
			}()
		}
	}()
	stop := make(chan struct{})
	drained := make(chan struct{})
	go func() {
		started := false
		for req := range requests {
			var f struct {
				Address string
				Port    uint32
			}
			if !started && req.Type == "tcpip-forward" && ssh.Unmarshal(req.Payload, &f) == nil && f.Address == "127.0.0.1" && int(f.Port) == port(reverse) {
				started = true
				check(req.Reply(true, nil))
				go serveReverse(conn, reverse)
				go func() {
					exercise(reverse.Addr().String(), stop)
					close(drained)
				}()
			} else {
				req.Reply(false, nil)
			}
		}
	}()
	ch, ok := <-channels
	if !ok || ch.ChannelType() != "session" {
		log.Fatal("expected session")
	}
	stream, reqs, err := ch.Accept()
	check(err)
	for req := range reqs {
		var cmd struct{ Text string }
		if req.Type != "exec" || ssh.Unmarshal(req.Payload, &cmd) != nil || cmd.Text != "echo-only" {
			req.Reply(false, nil)
			continue
		}
		check(req.Reply(true, nil))
		go ssh.DiscardRequests(reqs)
		n, err := io.Copy(stream, stream)
		check(err)
		// OpenSSH waits for outstanding forwards after the session receives EOF.
		close(stop)
		<-drained
		event(map[string]any{"sessionBytes": n})
		_, err = stream.SendRequest("exit-status", false, ssh.Marshal(struct{ Code uint32 }{0}))
		check(err)
		stream.Close()
		conn.Wait()
		return
	}
	log.Fatal("missing echo request")
}

func serveReverse(conn *ssh.ServerConn, l *net.TCPListener) {
	for {
		c, err := l.AcceptTCP()
		check(err)
		go func() {
			defer c.Close()
			req := struct {
				Host   string
				Port   uint32
				Origin string
				Source uint32
			}{"127.0.0.1", uint32(port(l)), "127.0.0.1", uint32(c.RemoteAddr().(*net.TCPAddr).Port)}
			ch, requests, err := conn.OpenChannel("forwarded-tcpip", ssh.Marshal(req))
			check(err)
			defer ch.Close()
			go ssh.DiscardRequests(requests)
			go func() { io.Copy(ch, c); ch.CloseWrite() }()
			io.Copy(c, ch)
		}()
	}
}

func exercise(addr string, stop <-chan struct{}) {
	c, err := net.DialTimeout("tcp4", addr, 3*time.Second)
	check(err)
	defer c.Close()
	payload := make([]byte, 4096)
	_, err = rand.Read(payload)
	check(err)
	reply := make([]byte, len(payload))
	ticker := time.NewTicker(200 * time.Millisecond)
	defer ticker.Stop()
	for seq := uint64(1); ; seq++ {
		select {
		case <-stop:
			return
		case <-ticker.C:
		}
		binary.BigEndian.PutUint64(payload, seq)
		check(c.SetDeadline(time.Now().Add(3 * time.Second)))
		n, err := c.Write(payload)
		check(err)
		if n != len(payload) {
			log.Fatal("short write")
		}
		_, err = io.ReadFull(c, reply)
		check(err)
		if !bytes.Equal(reply, payload) {
			log.Fatal("data mismatch")
		}
		event(map[string]any{"seq": seq})
	}
}

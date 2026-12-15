package frpmobile

import "testing"

func TestOptionsValidationAndLocalURL(t *testing.T) {
	visitor, err := NewVisitor(`{"serverAddress":"frps.example","serverPort":7000,"serverName":"genome-mini1","secretKey":"secret","bindPort":28080}`)
	if err != nil {
		t.Fatal(err)
	}
	if got := visitor.LocalURL(); got != "http://127.0.0.1:28080" {
		t.Fatalf("unexpected URL %q", got)
	}
	if Version() != "v0.72.1" {
		t.Fatalf("unexpected frp version %q", Version())
	}
}

func TestInvalidOptionsAreRejected(t *testing.T) {
	for _, input := range []string{
		`{}`,
		`{"serverAddress":"https://frps.example","serverPort":7000,"serverName":"node","secretKey":"secret","bindPort":28080}`,
		`{"serverAddress":"frps.example","serverPort":7000,"serverName":"node","secretKey":"","bindPort":28080}`,
		`{"serverAddress":"frps.example","serverPort":7000,"serverName":"node","secretKey":"secret","bindPort":0}`,
	} {
		if _, err := NewVisitor(input); err == nil {
			t.Fatalf("invalid options accepted: %s", input)
		}
	}
}

func TestStartAppliesDefaultsBeforeValidation(t *testing.T) {
	visitor, err := NewVisitor(`{"serverAddress":"127.0.0.1","serverPort":1,"serverName":"genome-test","secretKey":"synthetic","bindPort":28081}`)
	if err != nil {
		t.Fatal(err)
	}
	if err := visitor.Start(); err != nil {
		t.Fatalf("默认配置没有通过校验: %v", err)
	}
	visitor.Stop()
}

func TestStartAcceptsOptionalFrpsToken(t *testing.T) {
	visitor, err := NewVisitor(`{"serverAddress":"127.0.0.1","serverPort":1,"serverName":"genome-test","secretKey":"synthetic","authToken":"frps-only-token","bindPort":28082}`)
	if err != nil {
		t.Fatal(err)
	}
	if err := visitor.Start(); err != nil {
		t.Fatalf("带 frps 认证 token 的配置没有通过校验: %v", err)
	}
	visitor.Stop()
}

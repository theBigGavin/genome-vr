package main

import (
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"os"
	"time"

	frpmobile "github.com/thebiggavin/genome-vr/frp-mobile"
)

func main() {
	if err := run(); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}

func run() error {
	visitor, err := frpmobile.NewVisitor(os.Getenv("FRP_OPTIONS"))
	if err != nil {
		return err
	}
	if err := visitor.Start(); err != nil {
		return err
	}
	defer visitor.Stop()
	client := &http.Client{Timeout: 3 * time.Second}
	deadline := time.Now().Add(20 * time.Second)
	for time.Now().Before(deadline) {
		if message := visitor.LastError(); message != "" {
			return fmt.Errorf("visitor 失败：%s", message)
		}
		req, err := http.NewRequest(http.MethodGet, visitor.LocalURL()+"/v1/status", nil)
		if err != nil {
			return err
		}
		req.Header.Set("Authorization", "Bearer "+os.Getenv("GENOME_GATEWAY_TOKEN"))
		req.Header.Set("X-Genome-Protocol", "1")
		response, err := client.Do(req)
		if err == nil {
			body, readErr := io.ReadAll(io.LimitReader(response.Body, 1<<20))
			response.Body.Close()
			if response.StatusCode == http.StatusOK {
				var status struct {
					Version string `json:"version"`
				}
				if err := json.Unmarshal(body, &status); err != nil {
					return err
				}
				fmt.Printf("STCP 只读验收通过：节点版本 %s\n", status.Version)
				return nil
			}
			if readErr != nil {
				return readErr
			}
		}
		time.Sleep(150 * time.Millisecond)
	}
	return fmt.Errorf("STCP visitor 20 秒内未通过节点读取")
}

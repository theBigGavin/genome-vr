package frpmobile

import (
	"context"
	"encoding/json"
	"fmt"
	"net"
	"strings"
	"sync"

	"github.com/fatedier/frp/client"
	v1 "github.com/fatedier/frp/pkg/config/v1"
	"github.com/fatedier/frp/pkg/config/v1/validation"
	"github.com/fatedier/frp/pkg/config/source"
	"github.com/fatedier/frp/pkg/policy/security"
)

const frpVersion = "v0.72.1"

// Options 是 Swift 与 frp 之间唯一的有边界输入。secretKey 和 token 不进入日志。
type Options struct {
	ServerAddress string `json:"serverAddress"`
	ServerPort    int    `json:"serverPort"`
	ServerName    string `json:"serverName"`
	SecretKey     string `json:"secretKey"`
	AuthToken     string `json:"authToken,omitempty"`
	BindPort      int    `json:"bindPort"`
}

// Visitor 持有一个可停止的 frpc Service。Start 返回不代表网络已连接。
type Visitor struct {
	mu      sync.Mutex
	options Options
	service *client.Service
	cancel  context.CancelFunc
	done    chan error
}

func Version() string { return frpVersion }

func NewVisitor(optionsJSON string) (*Visitor, error) {
	var options Options
	if err := json.Unmarshal([]byte(optionsJSON), &options); err != nil {
		return nil, fmt.Errorf("visitor JSON 无效: %w", err)
	}
	if err := validateOptions(&options); err != nil {
		return nil, err
	}
	return &Visitor{options: options}, nil
}

func validateOptions(options *Options) error {
	if strings.TrimSpace(options.ServerAddress) == "" || strings.ContainsAny(options.ServerAddress, "/ ") {
		return fmt.Errorf("frps 地址无效")
	}
	if options.ServerPort < 1 || options.ServerPort > 65535 || options.BindPort < 1 || options.BindPort > 65535 {
		return fmt.Errorf("端口必须在 1..65535")
	}
	if strings.TrimSpace(options.ServerName) == "" || options.SecretKey == "" {
		return fmt.Errorf("serverName 和 secretKey 不能为空")
	}
	return nil
}

func (v *Visitor) Start() error {
	v.mu.Lock()
	defer v.mu.Unlock()
	if v.service != nil {
		return fmt.Errorf("visitor 已启动")
	}

	common := &v1.ClientCommonConfig{}
	common.ServerAddr = v.options.ServerAddress
	common.ServerPort = v.options.ServerPort
	common.LoginFailExit = new(bool)
	common.Log.Level = "warn"
	if v.options.AuthToken != "" {
		common.Auth.Method = "token"
		common.Auth.Token = v.options.AuthToken
	}
	visitorConfig := &v1.STCPVisitorConfig{}
	visitorConfig.Name = "genome-mobile"
	visitorConfig.Type = "stcp"
	visitorConfig.ServerName = v.options.ServerName
	visitorConfig.SecretKey = v.options.SecretKey
	visitorConfig.BindAddr = "127.0.0.1"
	visitorConfig.BindPort = v.options.BindPort
	visitorConfig.Transport.UseEncryption = true
	visitorConfig.Transport.UseCompression = false
	visitorConfig.Complete()
	if err := common.Complete(); err != nil {
		return fmt.Errorf("应用 frpc 默认值失败: %w", err)
	}

	unsafeFeatures := security.NewUnsafeFeatures(nil)
	validator := validation.NewConfigValidator(unsafeFeatures)
	if _, err := validator.ValidateClientCommonConfig(common); err != nil {
		return fmt.Errorf("frpc 配置无效: %w", err)
	}
	if err := validation.ValidateVisitorConfigurer(visitorConfig); err != nil {
		return fmt.Errorf("STCP visitor 配置无效: %w", err)
	}
	configSource := source.NewConfigSource()
	if err := configSource.ReplaceAll(nil, []v1.VisitorConfigurer{visitorConfig}); err != nil {
		return err
	}
	service, err := client.NewService(client.ServiceOptions{
		Common:                 common,
		ConfigSourceAggregator: source.NewAggregator(configSource),
		UnsafeFeatures:         unsafeFeatures,
	})
	if err != nil {
		return err
	}
	ctx, cancel := context.WithCancel(context.Background())
	v.service = service
	v.cancel = cancel
	v.done = make(chan error, 1)
	go func() {
		v.done <- service.Run(ctx)
	}()
	return nil
}

func (v *Visitor) Stop() {
	v.mu.Lock()
	defer v.mu.Unlock()
	if v.service == nil {
		return
	}
	v.cancel()
	v.service.Close()
	v.service = nil
	v.cancel = nil
}

func (v *Visitor) LocalURL() string {
	return "http://" + net.JoinHostPort("127.0.0.1", fmt.Sprintf("%d", v.options.BindPort))
}

func (v *Visitor) LastError() string {
	v.mu.Lock()
	defer v.mu.Unlock()
	if v.done == nil {
		return ""
	}
	select {
	case err := <-v.done:
		if err != nil {
			return err.Error()
		}
	default:
	}
	return ""
}

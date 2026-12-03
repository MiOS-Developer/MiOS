// Source: https://github.com/k3s-io/k3s/blob/v1.34.1%2Bk3s1/pkg/cli/cmds/agent.go
// Exact NodeIPFlag declaration from the version observed on the lead Blade.
// It deliberately has no EnvVars binding; K3S_NODE_IP is not a supported input.
	NodeIPFlag = &cli.StringSliceFlag{
		Name:        "node-ip",
		Aliases:     []string{"i"},
		Usage:       "(agent/networking) IPv4/IPv6 addresses to advertise for node",
		Destination: &AgentConfig.NodeIP,
	}

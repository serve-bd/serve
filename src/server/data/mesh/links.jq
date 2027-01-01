.imports[] | . as $i
| ($i.ip + "|" + $i.network + "|" + ($i.aliases | join(",")) + "|" + $img) as $spec
| { name: $i.name, spec: $spec, network: $i.network, body: {
    Image: $img, Cmd: ["link", $i.ip],
    Labels: { "serve.managed": "true", "serve.kind": "mesh-link", "serve.mesh-link": $spec },
    HostConfig: {
      NetworkMode: $i.network, CapAdd: ["NET_ADMIN"], Sysctls: { "net.ipv4.ip_forward": "1" },
      RestartPolicy: { Name: "unless-stopped" }, LogConfig: { Type: "json-file", Config: { "max-size": "1m", "max-file": "1" } } },
    NetworkingConfig: { EndpointsConfig: { ($i.network): { Aliases: $i.aliases } } } } }

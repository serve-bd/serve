FROM alpine:3.22.6
RUN apk add --no-cache wireguard-tools-wg wireguard-go iproute2 iptables iptables-legacy jq curl
COPY agent.sh /usr/local/bin/serve-mesh
COPY wg.jq rules.jq links.jq /usr/local/share/serve-mesh/
RUN chmod +x /usr/local/bin/serve-mesh
ENTRYPOINT ["/usr/local/bin/serve-mesh"]

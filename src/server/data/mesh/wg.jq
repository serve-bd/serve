"[Interface]\nPrivateKey = \(.privateKey)\nListenPort = \(.listenPort)\n\n"
+ ([.peers[] | "[Peer]\nPublicKey = \(.publicKey)\nAllowedIPs = \(.allowedIps | join(", "))\n"
  + (if .endpoint then "Endpoint = \(.endpoint)\n" else "" end)
  + "PersistentKeepalive = 25\n"] | join("\n"))

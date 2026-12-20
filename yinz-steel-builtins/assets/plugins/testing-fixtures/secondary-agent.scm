(define (load configuration)
  (yinz-then (yinz-wait-for-permissions '("RunCommands")) (lambda (_)
      (yinz-agent-register-provider (hash "kind" "secondary-agent" "executable" "secondary-worker")))))

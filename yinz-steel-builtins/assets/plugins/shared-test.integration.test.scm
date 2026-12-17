(require "./testing/common.scm")

(test "shared-test counts keys in the installed SDK pane" (lambda ()
    (s-start (hash "columns" 160 "rows" 40))
    (s-load "yinz:shared-test")
    (test-wait-for-text "your presses: 0")
    (s-key "x")
    (test-wait-for-text "your presses: 1")
    (test-wait-for-text "total: 1")))

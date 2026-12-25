; A module written by hand that sends requests. `cargo xtask abi-test` links
; it against a pack in both link modes, checks that the program holds the
; https client, which the programs without a network operation must not
; hold, and runs it against a server of its own. The scenario:
;
;   param url: string
;   param to: string
;   param digest: string
;
;   http.get url as page
;
;   net.download url:
;       to: to
;       sha256: digest
;
;   output [page.statusCode, page.body, page.changed]
;
; As a generated module, it gives the operations the defaults that the
; checker binds: maxBody, redirects and connectTimeout. The fields of the
; result of http.get after the common fields are statusCode (10), headers
; and body (12); `changed` is the field 5.

%v = type { i64, i64 }
%pos = type { ptr, i64, i64, i64 }
%arg = type { ptr, i64, i64, ptr, i64, ptr, i64 }
%step = type { i64, ptr, i64, i64, ptr, i64, ptr, i64, ptr, ptr, i64, ptr, i64, i64 }
%type = type { i64, ptr, ptr, ptr }
%param = type { ptr, i64, ptr, i64, ptr, ptr, i64, ptr, i64, ptr, i64, i64, i64, ptr, ptr, i64, i64, i64, ptr, i64 }
%program = type { ptr, i64, ptr, i64, i64, ptr, i64, ptr, ptr, i64, ptr, i64, ptr, i64, ptr, i64, ptr, ptr, i64, ptr, i64, ptr, ptr, i64 }

@s.file = private unnamed_addr constant [8 x i8] c"main.rcl"
@s.url = private unnamed_addr constant [3 x i8] c"url"
@s.to = private unnamed_addr constant [2 x i8] c"to"
@s.digest = private unnamed_addr constant [6 x i8] c"digest"
@s.string = private unnamed_addr constant [6 x i8] c"string"
@s.sha256 = private unnamed_addr constant [6 x i8] c"sha256"
@s.maxBody = private unnamed_addr constant [7 x i8] c"maxBody"
@s.redirects = private unnamed_addr constant [9 x i8] c"redirects"
@s.connectTimeout = private unnamed_addr constant [14 x i8] c"connectTimeout"

@positions = private constant [8 x %pos] [
  %pos { ptr @s.file, i64 8, i64 5, i64 1 },
  %pos { ptr @s.file, i64 8, i64 5, i64 10 },
  %pos { ptr @s.file, i64 8, i64 7, i64 1 },
  %pos { ptr @s.file, i64 8, i64 7, i64 14 },
  %pos { ptr @s.file, i64 8, i64 8, i64 9 },
  %pos { ptr @s.file, i64 8, i64 9, i64 13 },
  %pos { ptr @s.file, i64 8, i64 11, i64 8 },
  %pos { ptr @s.file, i64 8, i64 1, i64 7 }
]

@type.string = private constant %type { i64 7, ptr null, ptr null, ptr null }

@params = private constant [3 x %param] [
  %param { ptr @s.url, i64 3, ptr @s.url, i64 3, ptr @type.string, ptr @s.string, i64 6, ptr null, i64 0, ptr null, i64 0, i64 0, i64 0, ptr null, ptr null, i64 0, i64 0, i64 0, ptr null, i64 0 },
  %param { ptr @s.to, i64 2, ptr @s.to, i64 2, ptr @type.string, ptr @s.string, i64 6, ptr null, i64 0, ptr null, i64 0, i64 0, i64 1, ptr null, ptr null, i64 0, i64 0, i64 0, ptr null, i64 0 },
  %param { ptr @s.digest, i64 6, ptr @s.digest, i64 6, ptr @type.string, ptr @s.string, i64 6, ptr null, i64 0, ptr null, i64 0, i64 0, i64 2, ptr null, ptr null, i64 0, i64 0, i64 0, ptr null, i64 0 }
]

@args.get = private constant [4 x %arg] [
  %arg { ptr @s.url, i64 3, i64 1, ptr @arg.url, i64 0, ptr null, i64 0 },
  %arg { ptr @s.maxBody, i64 7, i64 0, ptr @arg.maxBody, i64 0, ptr null, i64 0 },
  %arg { ptr @s.redirects, i64 9, i64 0, ptr @arg.redirects, i64 0, ptr null, i64 0 },
  %arg { ptr @s.connectTimeout, i64 14, i64 0, ptr @arg.connectTimeout, i64 0, ptr null, i64 0 }
]

@args.download = private constant [5 x %arg] [
  %arg { ptr @s.url, i64 3, i64 3, ptr @arg.url, i64 0, ptr null, i64 0 },
  %arg { ptr @s.to, i64 2, i64 4, ptr @arg.to, i64 0, ptr null, i64 0 },
  %arg { ptr @s.sha256, i64 6, i64 5, ptr @arg.digest, i64 0, ptr null, i64 0 },
  %arg { ptr @s.redirects, i64 9, i64 2, ptr @arg.redirects, i64 0, ptr null, i64 0 },
  %arg { ptr @s.connectTimeout, i64 14, i64 2, ptr @arg.connectTimeout, i64 0, ptr null, i64 0 }
]

@steps = private constant [2 x %step] [
  %step { i64 1, ptr @rcl_op_http_get, i64 0, i64 4, ptr @args.get, i64 4, ptr null, i64 0, ptr null, ptr null, i64 0, ptr null, i64 0, i64 0 },
  %step { i64 1, ptr @rcl_op_net_download, i64 2, i64 0, ptr @args.download, i64 5, ptr null, i64 0, ptr null, ptr null, i64 0, ptr null, i64 0, i64 0 }
]

@program = private constant %program {
  ptr @positions, i64 8,
  ptr @params, i64 3,
  i64 4,
  ptr @steps, i64 2,
  ptr @output,
  ptr null, i64 0,
  ptr null, i64 0, ptr null, i64 0, ptr null, i64 0,
  ptr null, ptr null, i64 0, ptr null, i64 0, ptr null,
  ptr null, i64 0
}

define i32 @main(i32 %argc, ptr %argv) {
entry:
  call void @rcl_abi_1()
  %status = call i32 @rcl_run(i32 %argc, ptr %argv, ptr @program)
  ret i32 %status
}

; url
define internal i32 @arg.url(ptr %ctx, ptr %frame, ptr %out) {
entry:
  %url = call ptr @rcl_frame_get(ptr %frame, i64 1, i64 0)
  call void @rcl_v_copy(ptr %url, ptr %out)
  ret i32 0
}

; to: to
define internal i32 @arg.to(ptr %ctx, ptr %frame, ptr %out) {
entry:
  %to = call ptr @rcl_frame_get(ptr %frame, i64 1, i64 1)
  call void @rcl_v_copy(ptr %to, ptr %out)
  ret i32 0
}

; sha256: digest
define internal i32 @arg.digest(ptr %ctx, ptr %frame, ptr %out) {
entry:
  %digest = call ptr @rcl_frame_get(ptr %frame, i64 1, i64 2)
  call void @rcl_v_copy(ptr %digest, ptr %out)
  ret i32 0
}

; maxBody: 1 MiB
define internal i32 @arg.maxBody(ptr %ctx, ptr %frame, ptr %out) {
entry:
  call void @rcl_v_int(i64 1048576, ptr %out)
  ret i32 0
}

; redirects: 10
define internal i32 @arg.redirects(ptr %ctx, ptr %frame, ptr %out) {
entry:
  call void @rcl_v_int(i64 10, ptr %out)
  ret i32 0
}

; connectTimeout: 30s
define internal i32 @arg.connectTimeout(ptr %ctx, ptr %frame, ptr %out) {
entry:
  call void @rcl_v_duration(i64 30000000000, ptr %out)
  ret i32 0
}

; [page.statusCode, page.body, page.changed]
define internal i32 @output(ptr %ctx, ptr %frame, ptr %out) {
entry:
  %items = alloca [3 x %v]
  store [3 x %v] zeroinitializer, ptr %items
  %i0 = getelementptr [3 x %v], ptr %items, i64 0, i64 0
  %i1 = getelementptr [3 x %v], ptr %items, i64 0, i64 1
  %i2 = getelementptr [3 x %v], ptr %items, i64 0, i64 2
  %page = call ptr @rcl_frame_get(ptr %frame, i64 0, i64 3)
  call void @rcl_rec_get(ptr %page, i64 10, ptr %i0)
  call void @rcl_rec_get(ptr %page, i64 12, ptr %i1)
  call void @rcl_rec_get(ptr %page, i64 5, ptr %i2)
  call void @rcl_list_new(ptr %items, i64 3, ptr %out)
  call void @rcl_v_drop(ptr %i0)
  call void @rcl_v_drop(ptr %i1)
  call void @rcl_v_drop(ptr %i2)
  ret i32 0
}

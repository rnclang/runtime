; A program with an ssh session and a sudo session through it, written by
; hand as runcil would generate it (design/runtime.md, section 13.16):
;
;   sessions:
;       web: ssh: host: "web01", user: "deploy"
;       root: sudo: via: web
;   root.exec: ["id", "-u"]
;
; abi-test links it in both modes, checks that it holds the ssh client and
; that it stays below the size limit of a program with ssh and sudo
; (design/runtime.md, section 10), and runs it with --help, which loads its
; tables. It never opens a session.

%v = type { i64, i64 }
%pos = type { ptr, i64, i64, i64 }
%arg = type { ptr, i64, i64, ptr, i64, ptr, i64 }
%prop = type { i64, i64, ptr, ptr, i64, ptr }
%step = type { i64, ptr, i64, i64, ptr, i64, ptr, i64, ptr, ptr, i64, ptr, i64, i64 }
%session = type { i64, ptr, i64, ptr, ptr, ptr, i64, ptr, i64 }
%program = type { ptr, i64, ptr, i64, i64, ptr, i64, ptr, ptr, i64, ptr, i64, ptr, i64, ptr, i64, ptr, ptr, i64, ptr, i64, ptr, ptr, i64 }

@s.file = private unnamed_addr constant [8 x i8] c"main.rcl"
@s.web = private unnamed_addr constant [3 x i8] c"web"
@s.root = private unnamed_addr constant [4 x i8] c"root"
@s.host = private unnamed_addr constant [4 x i8] c"host"
@s.user = private unnamed_addr constant [4 x i8] c"user"
@s.web01 = private unnamed_addr constant [5 x i8] c"web01"
@s.deploy = private unnamed_addr constant [6 x i8] c"deploy"
@s.linux = private unnamed_addr constant [5 x i8] c"linux"
@s.Linux = private unnamed_addr constant [5 x i8] c"Linux"
@s.cmd = private unnamed_addr constant [3 x i8] c"cmd"
@s.id = private unnamed_addr constant [2 x i8] c"id"
@s.u = private unnamed_addr constant [2 x i8] c"-u"

@positions = private constant [5 x %pos] [
  %pos { ptr @s.file, i64 8, i64 1, i64 1 },
  %pos { ptr @s.file, i64 8, i64 2, i64 5 },
  %pos { ptr @s.file, i64 8, i64 3, i64 5 },
  %pos { ptr @s.file, i64 8, i64 4, i64 1 },
  %pos { ptr @s.file, i64 8, i64 4, i64 11 }
]

; The kinds come from `session_kinds` of abi.json: managed = 0. The row of
; ssh has the profile linux, whose kernel is Linux. `via` of root is the
; address of the row of web. An address names a row, so the table has no
; unnamed_addr.
@sessions = private constant [2 x %session] [
  %session { i64 0, ptr @s.web, i64 3, ptr @rcl_session_ssh, ptr null, ptr @s.linux, i64 5, ptr @s.Linux, i64 5 },
  %session { i64 0, ptr @s.root, i64 4, ptr @rcl_session_sudo, ptr @sessions, ptr null, i64 0, ptr null, i64 0 }
]

@settings.web = private constant [2 x %arg] [
  %arg { ptr @s.host, i64 4, i64 1, ptr @setting.host, i64 0, ptr null, i64 0 },
  %arg { ptr @s.user, i64 4, i64 1, ptr @setting.user, i64 0, ptr null, i64 0 }
]

@args.exec = private constant [1 x %arg] [
  %arg { ptr @s.cmd, i64 3, i64 4, ptr @arg.cmd, i64 0, ptr null, i64 0 }
]

; The key `target` (20) names the row of root.
@props.exec = private constant [1 x %prop] [
  %prop { i64 20, i64 3, ptr null, ptr null, i64 0, ptr getelementptr inbounds ([2 x %session], ptr @sessions, i64 0, i64 1) }
]

; Two steps of the kind `session` (4), one for each managed row, then exec.
@steps = private constant [3 x %step] [
  %step { i64 4, ptr null, i64 1, i64 0, ptr @settings.web, i64 2, ptr null, i64 0, ptr null, ptr null, i64 0, ptr null, i64 0, i64 0 },
  %step { i64 4, ptr null, i64 2, i64 1, ptr null, i64 0, ptr null, i64 0, ptr null, ptr null, i64 0, ptr null, i64 0, i64 0 },
  %step { i64 1, ptr @rcl_op_exec, i64 3, i64 0, ptr @args.exec, i64 1, ptr @props.exec, i64 1, ptr null, ptr null, i64 0, ptr null, i64 0, i64 0 }
]

@program = private constant %program {
  ptr @positions, i64 5,
  ptr null, i64 0,
  i64 0,
  ptr @steps, i64 3,
  ptr null,
  ptr null, i64 0,
  ptr @sessions, i64 2, ptr null, i64 0, ptr null, i64 0,
  ptr null, ptr null, i64 0, ptr null, i64 0, ptr null,
  ptr null, i64 0
}

define i32 @main(i32 %argc, ptr %argv) {
entry:
  call void @rcl_abi_1()
  %status = call i32 @rcl_run(i32 %argc, ptr %argv, ptr @program)
  ret i32 %status
}

define internal i32 @setting.host(ptr %ctx, ptr %frame, ptr %out) {
entry:
  call void @rcl_v_str(ptr @s.web01, i64 5, ptr %out)
  ret i32 0
}

define internal i32 @setting.user(ptr %ctx, ptr %frame, ptr %out) {
entry:
  call void @rcl_v_str(ptr @s.deploy, i64 6, ptr %out)
  ret i32 0
}

define internal i32 @arg.cmd(ptr %ctx, ptr %frame, ptr %out) {
entry:
  %items = alloca [2 x %v]
  store [2 x %v] zeroinitializer, ptr %items
  %i0 = getelementptr [2 x %v], ptr %items, i64 0, i64 0
  %i1 = getelementptr [2 x %v], ptr %items, i64 0, i64 1
  call void @rcl_v_str(ptr @s.id, i64 2, ptr %i0)
  call void @rcl_v_str(ptr @s.u, i64 2, ptr %i1)
  call void @rcl_list_new(ptr %items, i64 2, ptr %out)
  call void @rcl_v_drop(ptr %i0)
  call void @rcl_v_drop(ptr %i1)
  ret i32 0
}
